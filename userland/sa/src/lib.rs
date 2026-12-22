//! sa(8): summarize process accounting records (acct(5) version 3, as
//! Breenix K55 writes them) by command, user, or group, and keep running
//! totals in the savacct and usracct summary files.
#![forbid(unsafe_code)]
use bu_acct::Record;
use bu_opt::{Arg::*, Spec};
use std::{
    cmp::Ordering,
    collections::HashMap,
    ffi::{OsStr, OsString},
    fs::{self, File},
    io::{self, BufRead, Read, Write},
    path::{Path, PathBuf},
    process::ExitCode,
};

#[cfg(test)]
mod tests;

const NAME: &str = "sa";
const SAVACCT: &str = "/var/log/account/savacct";
const USRACCT: &str = "/var/log/account/usracct";
/// The summary files' row sizes: a name, a forked flag (savacct only) and a
/// count as 64-bit integers, then eight doubles.
const SAV_ROW: usize = 16 + 8 + 8 + 64;
const USR_ROW: usize = 32 + 8 + 64;
const HELP: &str = "Usage: sa [OPTION]... [FILE]
Summarize the process accounting records in FILE by command, user, or
group, adding the running totals kept in the summary files.

Reports:
  -m, --user-summary         one row per user
      --group-summary        one row per group
  -u, --print-users          one line per record: user, cpu seconds, memory,
                               I/O, and command; ignores the summary files
  -s, --merge                add FILE's records to the summary files and
                               print nothing
Rows:
  -a, --list-all-names       list commands used once or with unprintable
                               names, instead of grouping them as ***other
  -v, --threshold N          ask whether to group each command used N times
                               or fewer as **junk**, reading y or n from
                               standard input
  -f, --not-interactive      with -v, group them all without asking
      --separate-forks       accepted; forked commands always have their own
                               rows, marked with *
Columns:
  -c, --percentages          add each value's share of the total
  -j, --print-seconds        seconds per call instead of total minutes
  -l, --separate-times       user and system time in place of cpu
  -t, --print-ratio          real time divided by cpu time
  -p, --show-paging          minor and major faults and swaps
  -P, --show-paging-avg      the same, per call
  -D, --sort-tio             total I/O in place of the average (and sort by it)
  -K, --sort-ksec            the cpu-storage integral in place of memory (and
                               sort by it)
Order (the last given wins; largest first):
  -n, --sort-num-calls       calls
  -b, --sort-sys-user-div-calls  cpu time per call
  -d, --sort-avio            average I/O
  -k, --sort-cpu-avmem       average memory
      --sort-real-time       real time
  -r, --reverse-sort         reverse the order
The default order is total cpu time.
Files:
  -i, --dont-read-summary-files  leave the summary files out
      --other-acct-file FILE     read FILE
      --other-savacct-file FILE  the command summary file
      --other-usracct-file FILE  the user summary file
      --ahz HZ                   accepted; version 3 records always count
                                   100 ticks a second
  -h, --help                 show this help and exit
  -V, --version              show the version and exit

The files are /var/log/account/pacct, /var/log/account/savacct, and
/var/log/account/usracct. Times print as minutes (re real, cp cpu), I/O
as operations, and memory (k) as kilobytes per call.
";

/// Running sums for a command, user, or group.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Sums {
    pub count: u64,
    pub user: f64,
    pub sys: f64,
    pub real: f64,
    pub mem: f64,
    pub io: f64,
    pub minflt: f64,
    pub majflt: f64,
    pub swaps: f64,
}

impl Sums {
    fn record(r: &Record) -> Sums {
        Sums {
            count: 1,
            user: r.utime as f64 / bu_acct::AHZ,
            sys: r.stime as f64 / bu_acct::AHZ,
            real: f64::from(r.etime) / bu_acct::AHZ,
            // Kilobytes in four-kilobyte units, and I/O in ticks, as the
            // reference keeps them.
            mem: r.mem as f64 / 4.0,
            io: r.io as f64 / bu_acct::AHZ,
            minflt: r.minflt as f64,
            majflt: r.majflt as f64,
            swaps: r.swaps as f64,
        }
    }
    fn add(&mut self, other: &Sums) {
        self.count += other.count;
        self.user += other.user;
        self.sys += other.sys;
        self.real += other.real;
        self.mem += other.mem;
        self.io += other.io;
        self.minflt += other.minflt;
        self.majflt += other.majflt;
        self.swaps += other.swaps;
    }
    fn cpu(&self) -> f64 {
        self.user + self.sys
    }
    fn per_call(&self, value: f64) -> f64 {
        value / self.count as f64
    }
    /// The cpu-storage integral: memory per call times cpu seconds, or the
    /// whole memory sum when no cpu time was used.
    fn ksec(&self) -> f64 {
        let cpu = self.cpu();
        if cpu == 0.0 {
            self.mem
        } else {
            self.per_call(self.mem) * cpu
        }
    }
    /// What --sort-ksec orders by, as the reference does: the memory sum
    /// (not per call) times cpu seconds, or the memory sum alone.
    fn ksec_order(&self) -> f64 {
        let cpu = self.cpu();
        if cpu == 0.0 {
            self.mem
        } else {
            self.mem * cpu
        }
    }
    fn doubles(&self) -> [f64; 8] {
        [self.user, self.sys, self.real, self.mem, self.io, self.minflt, self.majflt, self.swaps]
    }
    fn from_doubles(count: u64, d: &[u8]) -> Sums {
        let f = |i: usize| f64::from_ne_bytes(d[i * 8..i * 8 + 8].try_into().expect("eight bytes"));
        Sums {
            count,
            user: f(0),
            sys: f(1),
            real: f(2),
            mem: f(3),
            io: f(4),
            minflt: f(5),
            majflt: f(6),
            swaps: f(7),
        }
    }
}

/// One row: a command (with whether it forked without exec), a user, or a
/// group.
#[derive(Clone, Debug)]
pub struct Row {
    pub name: Vec<u8>,
    pub forked: bool,
    pub sums: Sums,
}

/// Rows in the order they first appear, merged by key.
#[derive(Default)]
pub struct Table {
    rows: Vec<Row>,
    index: HashMap<(Vec<u8>, bool), usize>,
}

impl Table {
    fn add(&mut self, name: &[u8], forked: bool, sums: &Sums) {
        let key = (name.to_vec(), forked);
        match self.index.get(&key) {
            Some(&i) => self.rows[i].sums.add(sums),
            None => {
                self.index.insert(key, self.rows.len());
                self.rows.push(Row { name: name.to_vec(), forked, sums: sums.clone() });
            }
        }
    }
    fn total(&self) -> Sums {
        let mut total = Sums::default();
        for row in &self.rows {
            total.add(&row.sums);
        }
        total
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Sort {
    Cpu,
    Calls,
    CpuPerCall,
    Avio,
    Tio,
    Memory,
    Ksec,
    Real,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Report {
    Commands,
    Users,
    Groups,
    Records,
    Merge,
}

#[derive(Debug)]
struct Settings {
    report: Report,
    all: bool,
    percent: bool,
    seconds: bool,
    separate: bool,
    ratio: bool,
    paging: bool,
    paging_average: bool,
    tio: bool,
    ksec: bool,
    sort: Sort,
    reverse: bool,
    threshold: Option<u64>,
    force: bool,
    summaries: bool,
    acct: OsString,
    savacct: OsString,
    usracct: OsString,
}

fn usage_error(err: &mut dyn Write, message: &str) -> u8 {
    let _ = writeln!(err, "{NAME}: {message}\nTry '{NAME} --help' for more information.");
    1
}

/// A fatal error. The reference writes these to standard output, so they go
/// there too, with this command's prefix.
fn fail(out: &mut dyn Write, message: &str) -> u8 {
    let _ = writeln!(out, "{NAME}: {message}");
    1
}

/// A summary file that cannot be read or written during a merge.
fn cannot(err: &mut dyn Write, verb: &str, path: &OsStr, e: &io::Error) -> u8 {
    let _ = writeln!(err, "{NAME}: cannot {verb} {}: {}", path.to_string_lossy(), bu_diag::file_error(e));
    1
}

fn settings(args: &[OsString], out: &mut dyn Write, err: &mut dyn Write) -> Result<Settings, u8> {
    let table = [
        Spec::new("list-all-names", Some('a'), Flag),
        Spec::new("sort-sys-user-div-calls", Some('b'), Flag),
        Spec::new("percentages", Some('c'), Flag),
        Spec::new("sort-avio", Some('d'), Flag),
        Spec::new("sort-tio", Some('D'), Flag),
        Spec::new("not-interactive", Some('f'), Flag),
        Spec::new("dont-read-summary-files", Some('i'), Flag),
        Spec::new("print-seconds", Some('j'), Flag),
        Spec::new("sort-cpu-avmem", Some('k'), Flag),
        Spec::new("sort-ksec", Some('K'), Flag),
        Spec::new("separate-times", Some('l'), Flag),
        Spec::new("user-summary", Some('m'), Flag),
        Spec::new("group-summary", None, Flag),
        Spec::new("sort-num-calls", Some('n'), Flag),
        Spec::new("show-paging", Some('p'), Flag),
        Spec::new("show-paging-avg", Some('P'), Flag),
        Spec::new("reverse-sort", Some('r'), Flag),
        Spec::new("merge", Some('s'), Flag),
        Spec::new("print-ratio", Some('t'), Flag),
        Spec::new("print-users", Some('u'), Flag),
        Spec::new("threshold", Some('v'), Required),
        Spec::new("separate-forks", None, Flag),
        Spec::new("sort-real-time", None, Flag),
        Spec::new("ahz", None, Required),
        Spec::new("other-acct-file", None, Required),
        Spec::new("other-savacct-file", None, Required),
        Spec::new("other-usracct-file", None, Required),
        Spec::new("help", Some('h'), Flag),
        Spec::new("version", Some('V'), Flag),
    ];
    let parsed = bu_opt::getopt_native(&table, args).map_err(|reason| usage_error(err, &reason.to_string_lossy()))?;
    let mut s = Settings {
        report: Report::Commands,
        all: false,
        percent: false,
        seconds: false,
        separate: false,
        ratio: false,
        paging: false,
        paging_average: false,
        tio: false,
        ksec: false,
        sort: Sort::Cpu,
        reverse: false,
        threshold: None,
        force: false,
        summaries: true,
        acct: bu_acct::DEFAULT_FILE.into(),
        savacct: SAVACCT.into(),
        usracct: USRACCT.into(),
    };
    let (mut users, mut groups, mut records, mut merge) = (false, false, false, false);
    for option in &parsed.options {
        let value = option.value.unwrap_or_default();
        match option.name {
            "help" => {
                let _ = out.write_all(HELP.as_bytes());
                return Err(0);
            }
            "version" => {
                let _ = writeln!(out, "{}", bu_diag::version_line(NAME, env!("CARGO_PKG_VERSION")));
                return Err(0);
            }
            "list-all-names" => s.all = true,
            "percentages" => s.percent = true,
            "not-interactive" => s.force = true,
            "dont-read-summary-files" => s.summaries = false,
            "print-seconds" => s.seconds = true,
            "separate-times" => s.separate = true,
            "user-summary" => users = true,
            "group-summary" => groups = true,
            "show-paging" => s.paging = true,
            "show-paging-avg" => s.paging_average = true,
            "reverse-sort" => s.reverse = true,
            "merge" => merge = true,
            "print-ratio" => s.ratio = true,
            "print-users" => records = true,
            "sort-sys-user-div-calls" => s.sort = Sort::CpuPerCall,
            "sort-avio" => s.sort = Sort::Avio,
            "sort-cpu-avmem" => s.sort = Sort::Memory,
            "sort-num-calls" => s.sort = Sort::Calls,
            "sort-real-time" => s.sort = Sort::Real,
            "sort-tio" => {
                s.sort = Sort::Tio;
                s.tio = true;
            }
            "sort-ksec" => {
                s.sort = Sort::Ksec;
                s.ksec = true;
            }
            "threshold" => match bu_acct::atoi(value) {
                n if n >= 1 => s.threshold = Some(n as u64),
                _ => return Err(fail(out, "threshold must be one or greater")),
            },
            "ahz" => {
                if bu_acct::atoi(value) < 1 {
                    return Err(fail(out, "AHZ must be one or greater"));
                }
            }
            "other-acct-file" => s.acct = value.to_os_string(),
            "other-savacct-file" => s.savacct = value.to_os_string(),
            "other-usracct-file" => s.usracct = value.to_os_string(),
            _ => {}
        }
    }
    match parsed.operands.as_slice() {
        [] => {}
        [file] => s.acct = file.to_os_string(),
        many => {
            let list: Vec<String> = many.iter().map(|w| format!("`{}'", w.to_string_lossy())).collect();
            return Err(fail(out, &format!("extra arguments {} -- aborting", list.join(", "))));
        }
    }
    if records && (merge || users || groups) {
        return Err(fail(out, "can't specify `--merge' or `--user-summary' or `--group-summary' with `--print-users'"));
    }
    if merge && (users || groups) {
        return Err(fail(out, "can't specify `--user-summary' or `--group-summary' with `--merge'"));
    }
    s.report = match (records, merge, users, groups) {
        (true, ..) => Report::Records,
        (_, true, ..) => Report::Merge,
        (_, _, true, _) => Report::Users,
        (_, _, _, true) => Report::Groups,
        _ => Report::Commands,
    };
    Ok(s)
}

/// A file's bytes; an unreadable file (a directory, say) holds nothing.
fn read_all(path: &OsStr) -> io::Result<Vec<u8>> {
    let mut data = Vec::new();
    let mut file = File::open(path)?;
    let _ = file.read_to_end(&mut data);
    Ok(data)
}

fn name_field(bytes: &[u8]) -> &[u8] {
    &bytes[..bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len())]
}

/// A summary file's bytes. A missing file is an empty summary. For a merge,
/// which replaces the file, any other failure to open or read it is an
/// error, so its totals are never lost; a report goes on with what it read.
fn read_summary(path: &OsStr, merging: bool) -> io::Result<Vec<u8>> {
    let mut data = Vec::new();
    match File::open(path).and_then(|mut file| file.read_to_end(&mut data)) {
        Ok(_) => Ok(data),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) if merging => Err(e),
        Err(_) => Ok(data),
    }
}

/// Command rows from a savacct file; a short file adds nothing. The byte
/// after the name is the forked flag, and the seven after it are padding
/// the reference leaves as they were in memory.
fn read_savacct(data: &[u8], table: &mut Table) {
    for row in data.chunks_exact(SAV_ROW) {
        let count = u64::from_ne_bytes(row[24..32].try_into().expect("eight bytes"));
        table.add(name_field(&row[..16]), row[16] != 0, &Sums::from_doubles(count, &row[32..]));
    }
}

/// User rows from a usracct file.
fn read_usracct(data: &[u8], table: &mut Table) {
    for row in data.chunks_exact(USR_ROW) {
        let count = u64::from_ne_bytes(row[32..40].try_into().expect("eight bytes"));
        table.add(name_field(&row[..32]), false, &Sums::from_doubles(count, &row[40..]));
    }
}

/// Replace each file with its new bytes. Every replacement is written and
/// synced beside its file first, beside a copy of the old file kept until
/// every replacement has been renamed into place. When a rename
/// fails, the files already replaced get their old files back (or are
/// removed, if there were none), so a failed merge leaves all the old totals.
fn replace(files: &[(&OsStr, Vec<u8>)]) -> Result<(), (OsString, io::Error)> {
    replace_by(files, &mut |from, to| fs::rename(from, to))
}

/// `replace`, renaming through `rename`.
fn replace_by(files: &[(&OsStr, Vec<u8>)], rename: &mut dyn FnMut(&Path, &Path) -> io::Result<()>) -> Result<(), (OsString, io::Error)> {
    let mut staged: Vec<(PathBuf, PathBuf)> = Vec::new();
    let mut kept: Vec<Option<PathBuf>> = Vec::new();
    let discard = |staged: &[(PathBuf, PathBuf)], kept: &[Option<PathBuf>]| {
        for path in staged.iter().map(|(temporary, _)| temporary).chain(kept.iter().flatten()) {
            let _ = fs::remove_file(path);
        }
    };
    for (i, (path, bytes)) in files.iter().enumerate() {
        match stage(path, bytes, &i.to_string()).and_then(|pair| {
            staged.push(pair);
            keep(path, i)
        }) {
            Ok(old) => kept.push(old),
            Err(e) => {
                discard(&staged, &kept);
                return Err((path.to_os_string(), e));
            }
        }
    }
    for (i, (temporary, target)) in staged.iter().enumerate() {
        if let Err(e) = rename(temporary, target) {
            for ((_, replaced), old) in staged[..i].iter().zip(&kept) {
                // A copy that does not go back stays under its second name.
                let _ = match old {
                    Some(old) => rename(old, replaced),
                    None => fs::remove_file(replaced),
                };
            }
            discard(&staged[i..], &kept[i..]);
            return Err((target.as_os_str().to_os_string(), e));
        }
    }
    discard(&[], &kept);
    Ok(())
}

/// A copy of the old file at `path`, the `index`th replaced, written beside
/// it as its replacement is: a new file, so it takes none of the old one's
/// flags (an immutable file's copy can still be removed). `None` when there
/// is no old file.
fn keep(path: &OsStr, index: usize) -> io::Result<Option<PathBuf>> {
    match fs::read(path) {
        Ok(bytes) => stage(path, &bytes, &format!("{index}.old")).map(|(old, _)| Some(old)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// Write `bytes` to a new file beside `path` (beside the file a symbolic
/// link names), named for `tag`, with the old file's permissions; the new
/// file and the file it replaces.
fn stage(path: &OsStr, bytes: &[u8], tag: &str) -> io::Result<(PathBuf, PathBuf)> {
    let target = fs::canonicalize(path).unwrap_or_else(|_| PathBuf::from(path));
    let name = target.file_name().ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
    let mut staged_name = OsString::from(".");
    staged_name.push(name);
    staged_name.push(format!(".sa-{}-{tag}", std::process::id()));
    let temporary = target.with_file_name(staged_name);
    let mut file = fs::OpenOptions::new().write(true).create_new(true).open(&temporary)?;
    let written = fs::metadata(&target)
        .map_or(Ok(()), |old| file.set_permissions(old.permissions()))
        .and_then(|()| file.write_all(bytes))
        .and_then(|()| file.sync_all());
    match written {
        Ok(()) => Ok((temporary, target)),
        Err(e) => {
            let _ = fs::remove_file(&temporary);
            Err(e)
        }
    }
}

fn savacct_bytes(table: &Table) -> Vec<u8> {
    let mut out = Vec::new();
    for row in &table.rows {
        let mut name = row.name.clone();
        name.resize(16, 0);
        out.extend_from_slice(&name);
        out.extend_from_slice(&[u8::from(row.forked), 0, 0, 0, 0, 0, 0, 0]);
        out.extend_from_slice(&row.sums.count.to_ne_bytes());
        for d in row.sums.doubles() {
            out.extend_from_slice(&d.to_ne_bytes());
        }
    }
    out
}

fn usracct_bytes(table: &Table) -> Vec<u8> {
    let mut out = Vec::new();
    for row in &table.rows {
        let mut name = row.name.clone();
        name.resize(32, 0);
        out.extend_from_slice(&name[..32]);
        out.extend_from_slice(&row.sums.count.to_ne_bytes());
        for d in row.sums.doubles() {
            out.extend_from_slice(&d.to_ne_bytes());
        }
    }
    out
}

/// The sort key a row is ordered by, largest first.
fn key(sort: Sort, s: &Sums) -> f64 {
    match sort {
        Sort::Cpu => s.cpu(),
        Sort::Calls => s.count as f64,
        Sort::CpuPerCall => s.per_call(s.cpu()),
        Sort::Avio => s.per_call(s.io),
        Sort::Tio => s.io,
        Sort::Memory => s.per_call(s.mem),
        Sort::Ksec => s.ksec_order(),
        Sort::Real => s.real,
    }
}

fn order(sort: Sort, a: &Row, b: &Row) -> Ordering {
    let by = |x: f64, y: f64| y.partial_cmp(&x).unwrap_or(Ordering::Equal);
    by(key(sort, &a.sums), key(sort, &b.sums))
        .then_with(|| by(a.sums.cpu(), b.sums.cpu()))
        .then_with(|| b.sums.count.cmp(&a.sums.count))
        .then_with(|| a.name.cmp(&b.name))
        .then_with(|| a.forked.cmp(&b.forked))
}

/// The numeric columns of one row; `name` follows for named rows.
fn columns(s: &Settings, row: &Sums, total: &Sums) -> String {
    let mut line = format!("{:8}", row.count);
    let share = |part: f64, whole: f64| format!(" {:7.2}%", part / whole * 100.0);
    if s.percent {
        line += &share(row.count as f64, total.count as f64);
    }
    let scale = |v: f64| if s.seconds { row.per_call(v) } else { v / 60.0 };
    line += &format!("{:11.2}re", scale(row.real));
    if s.percent {
        line += &share(row.real, total.real);
    }
    if s.separate {
        line += &format!("{:11.2}u", scale(row.user));
        if s.percent {
            line += &share(row.user, total.user);
        }
        line += &format!("{:11.2}s", scale(row.sys));
        if s.percent {
            line += &share(row.sys, total.sys);
        }
    } else {
        line += &format!("{:11.2}cp", scale(row.cpu()));
        if s.percent {
            line += &share(row.cpu(), total.cpu());
        }
    }
    if s.ratio {
        if row.cpu() == 0.0 {
            line += "*ignore*re/cp";
        } else {
            line += &format!("{:8.1}re/cp", row.real / row.cpu());
        }
    }
    if s.paging {
        line += &format!("{:10.0}min {:10.0}maj {:10.0}swp ", row.minflt, row.majflt, row.swaps);
    } else if s.paging_average {
        line += &format!(
            "{:5.0}min/c {:5.0}maj/c {:5.0}swp/c ",
            row.per_call(row.minflt),
            row.per_call(row.majflt),
            row.per_call(row.swaps)
        );
    } else {
        if s.tio {
            line += &format!("{:10.0}tio", row.io);
        } else {
            line += &format!("{:10.0}avio", row.per_call(row.io));
        }
        if s.ksec {
            line += &format!("{:10.0}k*sec", row.ksec());
        } else {
            line += &format!("{:10.0}k", row.per_call(row.mem));
        }
    }
    line
}

/// Ask about each command used `threshold` times or fewer; the ones
/// answered yes (all of them with -f) become **junk**.
fn junk(s: &Settings, table: Table, input: &mut dyn BufRead, out: &mut dyn Write) -> Table {
    let Some(threshold) = s.threshold else { return table };
    let mut kept = Table::default();
    for row in table.rows {
        let yes = row.sums.count <= threshold
            && (s.force || {
                let mut name = vec![b' '; 16usize.saturating_sub(row.name.len())];
                name.extend_from_slice(&row.name);
                let _ = out.write_all(b"Junk `");
                let _ = out.write_all(&name);
                let _ = out.write_all(b"'? ");
                let _ = out.flush();
                let mut answer = String::new();
                input.read_line(&mut answer).is_ok() && answer.starts_with('y')
            });
        let name: &[u8] = if yes { b"**junk**" } else { &row.name };
        kept.add(name, row.forked, &row.sums);
    }
    // Fold the junk rows' forked and unforked halves into one row.
    fold(kept, b"**junk**")
}

/// Merge the forked and unforked rows called `name` into one, forked if
/// either was.
fn fold(table: Table, name: &[u8]) -> Table {
    let mut out = Table::default();
    let mut forked = false;
    let mut sums = None::<Sums>;
    for row in &table.rows {
        if row.name == name {
            forked |= row.forked;
            sums.get_or_insert_with(Sums::default).add(&row.sums);
        }
    }
    let mut placed = false;
    for row in table.rows {
        if row.name == name {
            if !placed {
                out.add(name, forked, sums.as_ref().expect("a folded row"));
                placed = true;
            }
        } else {
            out.add(&row.name, row.forked, &row.sums);
        }
    }
    out
}

/// Group commands used once, or with unprintable names, as ***other.
fn other(table: Table) -> Table {
    let mut out = Table::default();
    for row in table.rows {
        let lump = row.name != b"**junk**"
            && (row.sums.count == 1 || !row.name.iter().all(|&b| bu_acct::printable(b)));
        let name: &[u8] = if lump { b"***other" } else { &row.name };
        out.add(name, row.forked, &row.sums);
    }
    fold(out, b"***other")
}

fn print_table(s: &Settings, table: &Table, named: bool, out: &mut dyn Write) -> io::Result<()> {
    let total = table.total();
    if total.count == 0 {
        return Ok(());
    }
    let mut rows: Vec<&Row> = table.rows.iter().collect();
    rows.sort_by(|a, b| order(s.sort, a, b));
    if s.reverse {
        rows.reverse();
    }
    if named {
        out.write_all(columns(s, &total, &total).as_bytes())?;
        out.write_all(b"\n")?;
        for row in rows {
            out.write_all(columns(s, &row.sums, &total).as_bytes())?;
            out.write_all(b"   ")?;
            out.write_all(&row.name)?;
            if row.forked {
                out.write_all(b"*")?;
            }
            out.write_all(b"\n")?;
        }
    } else {
        writeln!(out, "{:32} {}", "", columns(s, &total, &total))?;
        for row in rows {
            out.write_all(&bu_acct::pad(&row.name, 32))?;
            writeln!(out, " {}", columns(s, &row.sums, &total))?;
        }
    }
    Ok(())
}

/// -u: one line per record.
fn print_records(records: &[Record], out: &mut dyn Write) -> io::Result<()> {
    let mut names: HashMap<u32, Vec<u8>> = HashMap::new();
    for r in records {
        let sums = Sums::record(r);
        let user = names.entry(r.uid).or_insert_with(|| bu_acct::user_name(r.uid));
        out.write_all(&bu_acct::pad(user, 8))?;
        write!(out, " {:6.2} cpu {:8.0}k mem {:6.0} io ", sums.cpu(), sums.mem, sums.io)?;
        out.write_all(&bu_acct::pad(&r.comm, 16))?;
        out.write_all(if r.forked() { b"*\n" } else { b"\n" })?;
    }
    Ok(())
}

pub fn run(args: &[OsString], input: &mut dyn BufRead, out: &mut dyn Write, err: &mut dyn Write) -> u8 {
    let s = match settings(args, out, err) {
        Ok(s) => s,
        Err(status) => return status,
    };
    // A missing accounting file leaves the summary files to report.
    let data = read_all(&s.acct).unwrap_or_else(|e| {
        let _ = writeln!(err, "{}", bu_acct::open_message(&s.acct, &e));
        Vec::new()
    });
    let (records, _) = bu_acct::records(&data);
    let written = match s.report {
        Report::Records => print_records(&records, out),
        Report::Commands | Report::Merge => {
            let merging = s.report == Report::Merge;
            let mut table = Table::default();
            if s.summaries {
                match read_summary(&s.savacct, merging) {
                    Ok(data) => read_savacct(&data, &mut table),
                    Err(e) => return cannot(err, "read", &s.savacct, &e),
                }
            }
            for r in &records {
                table.add(&r.comm, r.forked(), &Sums::record(r));
            }
            if merging {
                let mut users = Table::default();
                if s.summaries {
                    match read_summary(&s.usracct, merging) {
                        Ok(data) => read_usracct(&data, &mut users),
                        Err(e) => return cannot(err, "read", &s.usracct, &e),
                    }
                }
                for r in &records {
                    users.add(&bu_acct::user_name(r.uid), false, &Sums::record(r));
                }
                let files = [(s.savacct.as_os_str(), savacct_bytes(&table)), (s.usracct.as_os_str(), usracct_bytes(&users))];
                return match replace(&files) {
                    Ok(()) => 0,
                    Err((path, e)) => cannot(err, "write", &path, &e),
                };
            }
            if !s.all {
                table = other(junk(&s, table, input, out));
                // With only the lumped rows left there is nothing to list.
                if table.rows.iter().all(|row| row.name == b"***other" || row.name == b"**junk**") {
                    return 0;
                }
            }
            print_table(&s, &table, true, out)
        }
        Report::Users | Report::Groups => {
            let mut table = Table::default();
            let users = s.report == Report::Users;
            if users && s.summaries {
                if let Ok(data) = read_summary(&s.usracct, false) {
                    read_usracct(&data, &mut table);
                }
            }
            let mut names: HashMap<u32, Vec<u8>> = HashMap::new();
            for r in &records {
                let id = if users { r.uid } else { r.gid };
                let name = names.entry(id).or_insert_with(|| {
                    if users {
                        bu_acct::user_name(id)
                    } else {
                        bu_acct::group_name(id)
                    }
                });
                table.add(name, false, &Sums::record(r));
            }
            print_table(&s, &table, false, out)
        }
    };
    if written.is_err() {
        return 1;
    }
    0
}

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    bu_sys::restore_sigpipe();
    let args: Vec<_> = argv.skip(1).collect();
    let mut out = io::BufWriter::new(io::stdout().lock());
    let status = run(&args, &mut io::stdin().lock(), &mut out, &mut io::stderr().lock());
    if out.flush().is_err() {
        return ExitCode::FAILURE;
    }
    status.into()
}

