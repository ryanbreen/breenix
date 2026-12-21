//! zic(8) front end. Compile all zone data before publishing any files.
use super::*;
use std::os::unix::fs::{chown, OpenOptionsExt, PermissionsExt};
#[derive(Default)]
struct Options {
    root: PathBuf,
    local: Option<OsString>,
    at: Option<PathBuf>,
    posix: Option<OsString>,
    leaps: Option<OsString>,
    verbose: bool,
    fat: bool,
    existing: bool,
    mode: Option<u32>,
    uid: Option<u32>,
    gid: Option<u32>,
    lo: Option<i64>,
    hi: Option<i64>,
    redundant: Option<i64>,
    files: Vec<OsString>,
}
fn identity(value: &[u8], source: &str) -> Result<Option<u32>> {
    if value.is_empty() {
        return Ok(None);
    }
    let parse = |s: &[u8]| {
        std::str::from_utf8(s)
            .ok()?
            .parse::<u32>()
            .ok()
            .filter(|&id| id != u32::MAX)
    };
    if let Some(id) = parse(value) {
        return Ok(Some(id));
    }
    let bytes = input(OsStr::new(source)).map_err(|_| "cannot read account database")?;
    for row in bytes.split(|&c| c == b'\n') {
        let mut f = row.split(|&c| c == b':');
        if f.next() == Some(value) {
            return parse(f.nth(1).ok_or(BAD)?).map(Some).ok_or(BAD);
        }
    }
    Err("unknown owner or group")
}
fn stamp(s: &str) -> Result<i64> {
    s.strip_prefix('@')
        .and_then(|s| s.parse().ok())
        .ok_or("invalid timestamp")
}
impl Options {
    fn set(&mut self, key: u8, arg: OsString) -> Result<()> {
        let s = arg.to_str().unwrap_or("");
        match key {
            b'd' => self.root = arg.into(),
            b'b' => {
                self.fat = match s {
                    "fat" => true,
                    "slim" => false,
                    _ => return Err("expected fat or slim"),
                }
            }
            b'm' => {
                self.mode = Some(
                    u32::from_str_radix(s, 8)
                        .ok()
                        .filter(|m| *m <= 0o7777)
                        .ok_or("invalid file mode")?,
                )
            }
            b't' => self.at = Some(arg.into()),
            b'L' => self.leaps = Some(arg),
            b'l' => self.local = Some(arg),
            b'p' => self.posix = Some(arg),
            b'R' => self.redundant = Some(stamp(s)?),
            b'r' => {
                let (lo, hi) = s.split_once('/').unwrap_or((s, ""));
                self.lo = (!lo.is_empty()).then(|| stamp(lo)).transpose()?;
                self.hi = (!hi.is_empty()).then(|| stamp(hi)).transpose()?;
                if self.lo.unwrap_or(i64::MIN) >= self.hi.unwrap_or(i64::MAX)
                    || self.lo.is_none() && self.hi.is_none()
                {
                    return Err("invalid time range");
                }
            }
            b'u' => {
                let mut parts = arg.as_bytes().splitn(2, |&b| b == b':');
                self.uid = identity(parts.next().unwrap_or_default(), "/etc/passwd")?;
                self.gid = identity(parts.next().unwrap_or_default(), "/etc/group")?;
            }
            _ => return Err("unknown option"),
        }
        Ok(())
    }
    fn adjust(&self, z: &mut Zone, leaps: &[(i64, i32, bool)], fat_until: i64) {
        // Rolling leaps need the wall offset from the full rule expansion.
        let mut total = 0;
        for &(time, delta, rolling) in leaps {
            let t = if rolling {
                time - z.at(time).offset
            } else {
                time
            };
            let at = t + i64::from(total);
            total += delta;
            z.leaps.push((at, total));
        }
        if self.lo.is_none() && self.hi.is_none() {
            if let Some(start) = z.footer_start {
                let kind = z.at(start).clone();
                // Explicit times include leap corrections. Footer recurrences
                // do not, so the handoff also affects the displayed seconds.
                z.changes.retain(|(t, _)| {
                    *t <= start
                        || self.fat && *t < fat_until
                        || self.redundant.is_some_and(|end| *t < end)
                });
                // Even an unchanged type can mark a new era. Dropping
                // that marker would apply the footer to earlier years.
                if z.changes.last().is_none_or(|(t, _)| *t < start) {
                    z.changes.push((start, kind));
                }
            }
        }
        // Compare on the same time scale, including the correction
        // already in force just before each leap.
        let mut next = z.leaps.iter().peekable();
        let mut correction = 0;
        for (time, _) in &mut z.changes {
            while let Some(&&(at, count)) = next.peek() {
                if *time + correction < at {
                    break;
                }
                correction = i64::from(count);
                next.next();
            }
            *time += correction;
        }
        if let Some(lo) = self.lo {
            let kind = z.at(lo).clone();
            z.changes.retain(|(t, _)| *t > lo);
            z.changes.insert(0, (lo, kind));
            z.initial = Kind::unknown();
        }
        if let Some(hi) = self.hi {
            z.changes.retain(|(t, _)| *t < hi);
            z.change(hi, Kind::unknown());
            z.tail.clear();
        }
    }
    fn install(&self, path: &Path, content: Content<'_>) -> io::Result<()> {
        let parent = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
        if !self.existing {
            fs::create_dir_all(parent)?
        }
        // Do not follow an existing destination, including an old symlink.
        let tmp = parent.join(format!(".zic-{}", std::process::id()));
        match content {
            Content::Data(bytes) => {
                let mut f = fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .mode(0o644)
                    .open(&tmp)?;
                let result = (|| {
                    f.write_all(bytes)?;
                    if self.uid.is_some() || self.gid.is_some() {
                        chown(&tmp, self.uid, self.gid)?
                    }
                    if let Some(mode) = self.mode {
                        f.set_permissions(fs::Permissions::from_mode(mode))?
                    }
                    Ok::<_, io::Error>(())
                })();
                if let Err(e) = result {
                    let _ = fs::remove_file(&tmp);
                    return Err(e);
                }
            }
            Content::Link(src) => fs::hard_link(src, &tmp)?,
        }
        let result = fs::rename(&tmp, path);
        if result.is_err() || tmp != path {
            let _ = fs::remove_file(&tmp);
        }
        result
    }
    fn output(&self, name: &[u8]) -> io::Result<PathBuf> {
        if !safe(name) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let mut path = self.root.clone();
        let mut components = name.split(|&c| c == b'/').peekable();
        while let Some(component) = components.next() {
            path.push(OsStr::from_bytes(component));
            if components.peek().is_some() && path.is_symlink() {
                return Err(io::ErrorKind::InvalidInput.into());
            }
        }
        Ok(path)
    }
    fn link<'a>(&self, db: &'a Database, mut name: &'a [u8], dest: &Path) -> io::Result<()> {
        if name == b"-" {
            return match fs::remove_file(dest) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
                other => other,
            };
        }
        for _ in 0..=db.links.len() {
            if let Some(target) = db.links.get(name) {
                if self.verbose {
                    eprintln!("zic: warning: link to another link")
                }
                name = target;
            } else {
                let source = self.output(name)?;
                if source.is_symlink() {
                    return Err(io::ErrorKind::InvalidInput.into());
                }
                return self.install(dest, Content::Link(&source));
            }
        }
        Err(io::ErrorKind::InvalidInput.into())
    }
    fn run(&self) -> std::result::Result<(), ExitCode> {
        let bad = |s: &'static str| fail("zic", OsStr::new(""), s);
        let mut db = Database::default();
        for path in &self.files {
            let data = input(path).map_err(|e| fail("zic", path, e))?;
            db.parse(&data).map_err(|e| fail("zic", path, e))?;
        }
        let leaps = match &self.leaps {
            None => vec![],
            Some(path) => {
                leap_file(&input(path).map_err(|e| fail("zic", path, e))?).map_err(bad)?
            }
        };
        // Fat files keep the full calendar year following the last leap.
        // A December 31 23:59:60 entry normalizes to January 1 midnight.
        let leap_through = leaps.last().map_or(0, |&(t, _, _)| civil(t - 1).0 + 1);
        let fat_until = midnight(leap_through + 1, 1, 1).max(i64::from(i32::MAX) + 1);
        let mut through = 2038.max(leap_through);
        for t in [self.lo, self.hi, self.redundant].into_iter().flatten() {
            if t > midnight(10000, 1, 1) {
                return Err(bad("time range too large"));
            }
            if t > 0 {
                through = through.max(civil(t).0 + 1)
            }
        }
        let mut outputs = Vec::new();
        for name in db.zones.keys() {
            let invalid = |s| fail("zic", OsStr::from_bytes(name), s);
            let mut zone = db.compile(name, through).map_err(invalid)?;
            self.adjust(&mut zone, &leaps, fat_until);
            if self.verbose
                && std::iter::once(&zone.initial)
                    .chain(zone.changes.iter().map(|p| &p.1))
                    .any(|k| !(3..=6).contains(&k.name.len()))
            {
                eprintln!("zic: warning: abbreviation length outside 3 to 6 characters")
            }
            outputs.push((name, zone.encode(self.fat).map_err(invalid)?))
        }
        for (name, data) in outputs {
            self.output(name)
                .and_then(|p| self.install(&p, Content::Data(&data)))
                .map_err(|e| fail("zic", OsStr::from_bytes(name), e))?;
        }
        for (link, target) in &db.links {
            self.output(link)
                .and_then(|p| self.link(&db, target, &p))
                .map_err(|e| fail("zic", OsStr::from_bytes(link), e))?;
        }
        if let Some(name) = &self.local {
            let path = self
                .at
                .clone()
                .unwrap_or_else(|| self.root.join("localtime"));
            self.link(&db, name.as_bytes(), &path)
                .map_err(|e| fail("zic", path.as_os_str(), e))?;
        }
        if let Some(name) = &self.posix {
            self.link(&db, name.as_bytes(), &self.root.join("posixrules"))
                .map_err(|e| fail("zic", name, e))?;
        }
        Ok(())
    }
}
enum Content<'a> {
    Data(&'a [u8]),
    Link(&'a Path),
}
pub fn zic(argv: impl Iterator<Item = OsString>, version: &str) -> ExitCode {
    let mut args = argv.skip(1);
    let mut opts = Options {
        root: "/usr/share/zoneinfo".into(),
        ..Options::default()
    };
    while let Some(arg) = args.next() {
        if arg == "--help" {
            println!("Usage: zic [-Dv] [-b slim|fat] [-d DIR] [-l ZONE] [-L FILE] [-p ZONE]\n           [-m MODE] [-u OWNER[:GROUP]] [-r RANGE] [-R @TIME] [-t FILE] [FILE...]\nCompile time zone descriptions to TZif. Use - for standard input.");
            return ExitCode::SUCCESS;
        }
        if arg == "--version" {
            return bu_diag::Diagnostics("zic").version(version, 0);
        }
        if arg == "--" {
            opts.files.extend(args);
            break;
        }
        let b = arg.as_bytes();
        if b.len() < 2 || b[0] != b'-' {
            opts.files.push(arg);
            continue;
        }
        for (i, &flag) in b.iter().enumerate().skip(1) {
            match flag {
                b'v' => opts.verbose = true,
                b'D' => opts.existing = true,
                _ => {
                    if !b"dbmltLprRu".contains(&flag) {
                        return fail("zic", &arg, "unknown option");
                    }
                    let value = if i + 1 < b.len() {
                        OsStr::from_bytes(&b[i + 1..]).to_owned()
                    } else if let Some(value) = args.next() {
                        value
                    } else {
                        return fail("zic", &arg, "option requires an argument");
                    };
                    if let Err(e) = opts.set(flag, value) {
                        return fail("zic", &arg, e);
                    }
                    break;
                }
            }
        }
    }
    opts.run().err().unwrap_or(ExitCode::SUCCESS)
}
