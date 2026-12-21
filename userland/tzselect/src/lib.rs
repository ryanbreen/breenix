//! Interactive time zone selection. Only the confirmed TZ value goes to stdout.
#![forbid(unsafe_code)]
mod coord;
use bu_diag::Diagnostics;
use bu_opt::{Arg, Spec};
use coord::Coord;
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::{OsStr, OsString},
    fs,
    io::{self, BufRead, Write},
    os::unix::ffi::OsStrExt,
    path::{Component, Path, PathBuf},
    process::ExitCode,
};

const OPTIONS: &[Spec] = &[
    Spec::new("c", Some('c'), Arg::Required),
    Spec::new("n", Some('n'), Arg::Required),
    Spec::new("help", None, Arg::Flag),
    Spec::new("version", None, Arg::Flag),
];
const HELP: &str = "Usage: tzselect [-c LATITUDE+LONGITUDE] [-n COUNT]\n\
Choose a time zone from the installed tables. Supply two signed coordinates\n\
to list the nearest locations. COUNT limits that list (default 10).\n";

fn invalid(arg: &OsStr, message: &str) -> ExitCode {
    let mut err = io::stderr().lock();
    let _ = err
        .write_all(b"tzselect: ")
        .and_then(|_| err.write_all(arg.as_bytes()))
        .and_then(|_| writeln!(err, ": {message}"));
    ExitCode::FAILURE
}

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let diag = Diagnostics("tzselect");
    let args: Vec<_> = argv.skip(1).collect();
    let parsed = match bu_opt::getopt_native(OPTIONS, &args) {
        Ok(p) => p,
        Err(e) => return diag.usage_os(&e, 1),
    };
    let mut near = None;
    let mut limit = 10;
    for opt in parsed.options {
        let arg = opt.value.unwrap_or_default();
        match opt.name {
            "c" => match Coord::parse(arg.as_bytes()) {
                Some(c) => near = Some(c),
                None => return invalid(arg, "invalid coordinates"),
            },
            "n" => match arg.to_str().and_then(|s| s.parse::<usize>().ok()) {
                Some(n) if n > 0 => limit = n,
                _ => return invalid(arg, "invalid limit"),
            },
            "version" => return diag.version(env!("CARGO_PKG_VERSION"), 0),
            _ => return diag.help(HELP, 0),
        }
    }
    if let Some(arg) = parsed.operands.first() {
        return invalid(arg, "unknown argument");
    }
    let root = std::env::var_os("TZDIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/usr/share/zoneinfo"));
    let mut menu = Menu {
        input: io::stdin().lock(),
        output: io::stderr().lock(),
    };
    let result = menu.select(&root, near, limit).and_then(|mut name| {
        name.push(b'\n');
        io::stdout().lock().write_all(&name)
    });
    drop(menu);
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => ExitCode::FAILURE,
        Err(e) => diag.error(e, 1),
    }
}

struct Zone<'a> {
    countries: &'a [u8],
    coord: Coord,
    area: &'a [u8],
    name: &'a [u8],
    label: Vec<u8>,
}

fn records(data: &[u8]) -> impl Iterator<Item = &[u8]> {
    data.split(|&b| b == b'\n')
        .filter(|line| !line.is_empty() && !line.starts_with(b"#"))
}

impl<'a> Zone<'a> {
    fn parse(row: &'a [u8]) -> Option<Self> {
        let mut fields = row.splitn(4, |&b| b == b'\t');
        let countries = fields.next()?;
        let coord = Coord::parse(fields.next()?)?;
        let name = fields.next()?;
        if !Path::new(OsStr::from_bytes(name))
            .components()
            .all(|c| matches!(c, Component::Normal(_)))
        {
            return None;
        }
        let area = name.split(|&b| b == b'/').next()?;
        let mut label = name.to_vec();
        if let Some(comment) = fields.next().filter(|s| !s.is_empty()) {
            label.extend_from_slice(b" (");
            label.extend_from_slice(comment);
            label.push(b')');
        }
        Some(Self {
            countries,
            coord,
            area,
            name,
            label,
        })
    }
}

struct Menu<R, W> {
    input: R,
    output: W,
}
impl<R: BufRead, W: Write> Menu<R, W> {
    fn read(&mut self) -> io::Result<Vec<u8>> {
        self.output.flush()?;
        let mut value = vec![];
        if self.input.read_until(b'\n', &mut value)? == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        Ok(value.trim_ascii().to_vec())
    }
    fn ask(&mut self, title: &[u8], choices: &[&[u8]]) -> io::Result<usize> {
        if choices.is_empty() {
            return Err(io::Error::other("no matching locations"));
        }
        self.output.write_all(title)?;
        for (i, s) in choices.iter().enumerate() {
            write!(self.output, "\n{}) ", i + 1)?;
            self.output.write_all(s)?;
        }
        writeln!(self.output)?;
        loop {
            write!(self.output, "#? ")?;
            if let Some(i) = std::str::from_utf8(&self.read()?)
                .ok()
                .and_then(|s| s.parse::<usize>().ok())
                .filter(|i| (1..=choices.len()).contains(i))
            {
                return Ok(i - 1);
            }
            writeln!(self.output, "Choose a number from 1 to {}.", choices.len())?;
        }
    }
    fn select(&mut self, root: &Path, near: Option<Coord>, limit: usize) -> io::Result<Vec<u8>> {
        let table =
            fs::read(root.join("zone1970.tab")).or_else(|_| fs::read(root.join("zone.tab")))?;
        let iso = fs::read(root.join("iso3166.tab"))?;
        let countries: BTreeMap<_, _> = records(&iso)
            .filter_map(|line| {
                let mut fields = line.splitn(2, |&b| b == b'\t');
                Some((fields.next()?, fields.next()?))
            })
            .collect();
        let zones: Vec<_> = records(&table).filter_map(Zone::parse).collect();
        if zones.is_empty() {
            return Err(io::Error::other("empty zone table"));
        }
        let mut areas: Vec<_> = zones
            .iter()
            .map(|z| z.area)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let coords = areas.len();
        areas.extend([b"Enter coordinates".as_slice(), b"Enter a TZ value"]);
        loop {
            let mut candidates: Vec<_> = zones.iter().collect();
            let mut point = near;
            if point.is_none() {
                let index = self.ask(b"Select a continent or ocean.", &areas)?;
                if index > coords {
                    write!(self.output, "TZ value: ")?;
                    let tz = self.read()?;
                    if !tz.is_empty() && !tz.contains(&0) && self.confirm(&tz)? {
                        return Ok(tz);
                    }
                    continue;
                }
                if index == coords {
                    write!(self.output, "Signed latitude and longitude: ")?;
                    point = Coord::parse(&self.read()?);
                    if point.is_none() {
                        writeln!(self.output, "Invalid coordinates.")?;
                        continue;
                    }
                } else {
                    candidates.retain(|z| z.area == areas[index]);
                    let codes: BTreeSet<_> = candidates
                        .iter()
                        .flat_map(|z| z.countries.split(|&b| b == b','))
                        .collect();
                    if codes.len() > 1 {
                        let mut choices: Vec<_> = codes
                            .into_iter()
                            .map(|code| (countries.get(code).copied().unwrap_or(code), code))
                            .collect();
                        choices.sort_unstable();
                        let ix = self.ask(
                            b"Select a country.",
                            &choices.iter().map(|c| c.0).collect::<Vec<_>>(),
                        )?;
                        candidates.retain(|z| {
                            z.countries
                                .split(|&b| b == b',')
                                .any(|c| c == choices[ix].1)
                        });
                    }
                }
            }
            let title: &[u8] = if let Some(loc) = point {
                candidates.sort_by(|a, b| loc.distance(a.coord).total_cmp(&loc.distance(b.coord)));
                candidates.truncate(limit);
                b"Select a nearby location."
            } else {
                b"Select a region."
            };
            let ix = if point.is_some() || candidates.len() > 1 {
                self.ask(
                    title,
                    &candidates
                        .iter()
                        .map(|z| z.label.as_slice())
                        .collect::<Vec<_>>(),
                )?
            } else {
                0
            };
            let name = candidates[ix].name;
            if !bu_tzif::valid(&fs::read(root.join(OsStr::from_bytes(name)))?) {
                return Err(io::Error::other("invalid zone file"));
            }
            if self.confirm(name)? {
                return Ok(name.to_vec());
            }
        }
    }
    fn confirm(&mut self, name: &[u8]) -> io::Result<bool> {
        let question = [b"Use ".as_slice(), name, b"?"].concat();
        Ok(self.ask(&question, &[b"Yes", b"No"])? == 0)
    }
}
