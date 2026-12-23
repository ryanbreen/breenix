//! ac(1): total the time users were logged in, from the login and logout
//! records of wtmp (utmp(5)).
//!
//! The totals and the reports on a file's problems are those of GNU acct
//! 6.6.4's ac, observed as a black box on files built for the purpose.
#![forbid(unsafe_code)]
use bu_opt::{Arg::*, Spec};
use bu_time::{Timestamp, Zone};
use bu_utmp::{Layout, Record, BOOT, DEAD, INIT, LOGIN, NEW_TIME, OLD_TIME, RUN_LEVEL, USER};
use std::{
    ffi::{OsStr, OsString},
    fmt::Display,
    fs,
    io::{self, BufWriter, Write},
    os::unix::ffi::OsStrExt,
    process::ExitCode,
};

mod table;
use table::Table;

const NAME: &str = "ac";
const HELP: &str = "Usage: ac [OPTION]... [USER]...
Print how many hours users were logged in, for all users or for each USER.

  -d, --daily-totals       print a total for each day
  -p, --individual-totals  print a total for each user
  -f, --file FILE          read FILE; repeat for more
  -a, --all-days           with -d, keep each day's time apart: without it, a
                             day with no records is counted with the next one
                             that has some
  -y, --print-year         print the year in dates
  -z, --print-zeros        print totals that are zero
      --complain           report the problems found in the records
      --reboots            count time up to a reboot with no logout before it
      --supplants          count time up to the next login on the terminal
                             when there is no logout between
      --timewarps          count time up to the end of the day when the
                             records jump in time
      --compatibility      the three options above
      --tw-leniency N      let records go back up to N seconds (60)
      --tw-suspicious N    take a gap of more than N seconds for a jump
                             (31536000, a year)
  -h, --help               show this help and exit
  -V, --version            show the version and exit

The default file is /var/log/wtmp.
";

/// What the options ask for.
struct Settings {
    daily: bool,
    individual: bool,
    all_days: bool,
    year: bool,
    zeros: bool,
    complain: bool,
    reboots: bool,
    supplants: bool,
    timewarps: bool,
    leniency: i64,
    suspicious: i64,
    /// The users to count, or none for all of them.
    people: Vec<Vec<u8>>,
}

/// Why a run stops before its end.
enum Stop {
    /// A login that would count for less than no time.
    Negative,
    Write(io::Error),
}

impl From<io::Error> for Stop {
    fn from(e: io::Error) -> Self {
        Stop::Write(e)
    }
}

struct Session {
    user: Vec<u8>,
    since: i64,
}

/// The records read so far.
struct Ledger<'a> {
    settings: &'a Settings,
    zone: &'a Zone,
    out: &'a mut dyn Write,
    /// The open sessions, by terminal.
    sessions: Table<Session>,
    /// Seconds for each user since the last totals were printed.
    totals: Table<i64>,
    /// The last record's time.
    last: i64,
    /// Midnight at the start of the day being totalled.
    day: Option<i64>,
    /// The time of a clock change's first record, awaiting its second.
    old_time: Option<i64>,
    /// The file and record in hand, for reports.
    file: Vec<u8>,
    number: u64,
}

fn date(zone: &Zone, seconds: i64, format: &str) -> String {
    bu_utmp::date(zone, seconds, format)
}

impl Ledger<'_> {
    /// Midnight at the start of the local day `days` after the one `time` is in.
    fn midnight(&self, time: i64, days: i64) -> i64 {
        Timestamp::new(time, 0).and_then(|t| self.zone.midnight(t, days)).map_or(time, |t| t.seconds())
    }

    fn problem(&mut self, what: impl Display) -> io::Result<()> {
        self.out.write_all(&self.file)?;
        writeln!(self.out, ":{}: problem: {what}", self.number)
    }

    fn complain(&mut self, what: impl Display) -> io::Result<()> {
        if self.settings.complain {
            self.problem(what)?;
        }
        Ok(())
    }

    /// Count a session's time up to `until`, `why` being what ended it.
    fn credit(&mut self, user: &[u8], since: i64, until: i64, why: &str) -> Result<(), Stop> {
        let seconds = until - since;
        if seconds < 0 {
            let user = String::from_utf8_lossy(user);
            self.problem(format_args!("update user {user} (for {why}) with {seconds} seconds?!"))?;
            return Err(Stop::Negative);
        }
        let people = &self.settings.people;
        if !people.is_empty() && !people.iter().any(|p| p == user) {
            return Ok(());
        }
        match self.totals.get_mut(user) {
            Some(total) => *total += seconds,
            None => self.totals.insert(user, seconds),
        }
        Ok(())
    }

    /// Count every open session up to `until`, leaving them open from there.
    fn credit_all(&mut self, until: i64, why: &str) -> Result<(), Stop> {
        let mut sessions = std::mem::replace(&mut self.sessions, Table::new());
        for session in sessions.values_mut() {
            self.credit(&session.user, session.since, until, why)?;
            session.since = until;
        }
        self.sessions = sessions;
        Ok(())
    }

    /// Print the totals since the last ones, under a day's date or as the
    /// whole run's, and start again from none.
    fn print(&mut self, day: Option<&str>) -> io::Result<()> {
        let hours = |seconds: i64| seconds as f64 / 3600.0;
        let s = self.settings;
        let total: i64 = self.totals.iter().map(|(_, seconds)| seconds).sum();
        // The year widens the date's column by a tab.
        let tab = if s.year { "\t\t" } else { "\t" };
        if s.individual {
            for (user, &seconds) in self.totals.iter().filter(|(_, &seconds)| s.zeros || seconds != 0) {
                self.out.write_all(tab.as_bytes())?;
                self.out.write_all(&bu_acct::pad(user, 32))?;
                writeln!(self.out, " {:8.2}", hours(seconds))?;
            }
        }
        self.totals.clear();
        match day {
            None => writeln!(self.out, "{tab}total {:11.2}", hours(total)),
            Some(_) if total == 0 && !s.zeros => Ok(()),
            Some(day) => writeln!(self.out, "{day}\ttotal {:11.2}", hours(total)),
        }
    }

    /// End the day in hand, whose totals are printed with --daily-totals.
    fn end_day(&mut self) -> io::Result<()> {
        let (Some(day), true) = (self.day, self.settings.daily) else {
            return Ok(());
        };
        let label = date(self.zone, day, if self.settings.year { "%b %e %Y" } else { "%b %e" });
        self.print(Some(&label))
    }

    /// Bring the day in hand up to the one `time` is in. It never goes back: a
    /// record a little out of order counts with the later day.
    fn advance(&mut self, time: i64) -> Result<(), Stop> {
        let today = self.midnight(time, 0);
        let each_day = self.settings.all_days && self.settings.daily;
        while let Some(day) = self.day.filter(|&day| day < today) {
            let next = self.midnight(day, 1);
            self.credit_all(next, "midnight logout")?;
            self.end_day()?;
            self.day = Some(if each_day { next } else { today });
        }
        self.day.get_or_insert(today);
        Ok(())
    }

    fn end_sessions(&mut self, time: i64, why: &str, count: bool) -> Result<(), Stop> {
        if count {
            self.credit_all(time, why)?;
        }
        self.sessions.clear();
        Ok(())
    }

    fn record(&mut self, r: &Record) -> Result<(), Stop> {
        let time = r.seconds;
        // A clock change is two records: the old time and the new.
        if r.kind == NEW_TIME || r.line == b"{" {
            match self.old_time.take() {
                Some(old) => {
                    for session in self.sessions.values_mut() {
                        session.since += time - old;
                    }
                    self.day = Some(self.midnight(time, 0));
                }
                None => {
                    self.complain("unpaired time record (ignored)")?;
                    let today = self.midnight(time, 0);
                    self.day.get_or_insert(today);
                }
            }
            self.last = time;
            return Ok(());
        }
        if time < self.last - self.settings.leniency || time > self.last + self.settings.suspicious {
            let format = "%a %b %e %H:%M:%S %Y";
            let (from, to) = (date(self.zone, self.last, format), date(self.zone, time, format));
            self.complain(format_args!("time warp ({from} -> {to})"))?;
            let end = self.midnight(self.day.unwrap_or(self.last), 1);
            self.end_sessions(end, "time warp", self.settings.timewarps)?;
            let today = self.midnight(time, 0);
            self.day.get_or_insert(today);
            self.end_day()?;
            self.day = Some(today);
        } else {
            self.advance(time)?;
        }
        self.last = time;
        if r.kind == OLD_TIME || r.line == b"|" {
            self.old_time = Some(time);
            return Ok(());
        }
        // A reboot is recorded when the system starts, a shutdown when it
        // stops; run levels 0 and 6 stop it too.
        let system = r.line == b"~";
        if r.kind == BOOT || (system && r.user == b"reboot") {
            return self.end_sessions(time, "reboot", self.settings.reboots);
        }
        let level = r.kind == RUN_LEVEL;
        if (r.user == b"shutdown" && (level || system)) || (level && matches!(r.pid as u8, b'0' | b'6')) {
            return self.end_sessions(time, "shutdown", true);
        }
        if matches!(r.kind, RUN_LEVEL | INIT | LOGIN) {
            return Ok(());
        }
        let logout = r.kind == DEAD || r.user.is_empty();
        if r.line.is_empty() {
            if !logout && r.kind == USER {
                self.complain("trying to hash rec with ut_line == NULL")?;
            }
            return Ok(());
        }
        let line = String::from_utf8_lossy(&r.line);
        if logout {
            match self.sessions.remove(&r.line) {
                Some(s) => self.credit(&s.user, s.since, time, "logout")?,
                None => self.complain(format_args!("missing login record for `{line}'"))?,
            }
            return Ok(());
        }
        let session = Session { user: r.user.clone(), since: time };
        let Some(open) = self.sessions.get_mut(&r.line) else {
            self.sessions.insert(&r.line, session);
            return Ok(());
        };
        let last = std::mem::replace(open, session);
        self.complain(format_args!("duplicate record for line `{line}'"))?;
        if self.settings.supplants {
            self.credit(&last.user, last.since, time, "supplant")?;
        }
        Ok(())
    }

    /// Count the sessions still open up to now, and print what is left.
    fn finish(&mut self, now: i64) -> Result<(), Stop> {
        let now = now.max(self.last);
        if self.day.is_none() {
            self.day = Some(self.midnight(self.last, 0));
        }
        self.advance(now)?;
        self.credit_all(now, "end of file")?;
        if self.settings.daily {
            let label = if self.settings.year { "Today\t" } else { "Today" };
            self.print(Some(label))?;
        } else {
            self.print(None)?;
        }
        Ok(self.out.flush()?)
    }
}

/// Read each file in turn as one history. A file that does not open is
/// reported and passed over; a directory, or a partial record at a file's
/// end, holds no records.
fn total(files: &[&OsStr], ledger: &mut Ledger<'_>, now: i64, err: &mut dyn Write) -> Result<(), Stop> {
    for file in files {
        let data = match fs::read(file) {
            Ok(data) => data,
            Err(e) if e.kind() == io::ErrorKind::IsADirectory => Vec::new(),
            Err(e) => {
                let _ = writeln!(err, "{}", bu_acct::open_message(file, &e));
                continue;
            }
        };
        let layout = Layout::guess(&data);
        ledger.file = file.as_bytes().to_vec();
        for (n, raw) in data.chunks_exact(layout.size()).enumerate() {
            ledger.number = n as u64 + 1;
            ledger.record(&Record::decode(raw, layout))?;
        }
    }
    ledger.finish(now)
}

fn usage(err: &mut dyn Write, message: impl Display) -> u8 {
    let _ = writeln!(err, "{NAME}: {message}\nTry '{NAME} --help' for more information.");
    1
}

fn fail(err: &mut dyn Write, message: impl Display) -> u8 {
    let _ = writeln!(err, "{NAME}: {message}");
    1
}

pub fn run(args: &[OsString], zone: &Zone, now: i64, out: &mut dyn Write, err: &mut dyn Write) -> u8 {
    let table = [
        Spec::new("daily-totals", Some('d'), Flag),
        Spec::new("individual-totals", Some('p'), Flag),
        Spec::new("file", Some('f'), Required),
        Spec::new("complain", None, Flag),
        Spec::new("reboots", None, Flag),
        Spec::new("supplants", None, Flag),
        Spec::new("timewarps", None, Flag),
        Spec::new("compatibility", None, Flag),
        Spec::new("all-days", Some('a'), Flag),
        Spec::new("tw-leniency", None, Required),
        Spec::new("tw-suspicious", None, Required),
        Spec::new("print-year", Some('y'), Flag),
        Spec::new("print-zeros", Some('z'), Flag),
        Spec::new("version", Some('V'), Flag),
        Spec::new("help", Some('h'), Flag),
    ];
    let parsed = match bu_opt::getopt_native(&table, args) {
        Ok(parsed) => parsed,
        Err(reason) => return usage(err, reason.to_string_lossy()),
    };
    let mut s = Settings {
        daily: false,
        individual: false,
        all_days: false,
        year: false,
        zeros: false,
        complain: false,
        reboots: false,
        supplants: false,
        timewarps: false,
        leniency: 60,
        suspicious: 31_536_000,
        people: parsed.operands.iter().map(|p| p.as_bytes().to_vec()).collect(),
    };
    let mut files = Vec::new();
    for option in &parsed.options {
        let value = option.value.unwrap_or_default();
        match option.name {
            "daily-totals" => s.daily = true,
            "individual-totals" => s.individual = true,
            "file" => files.push(value),
            "complain" => s.complain = true,
            "reboots" => s.reboots = true,
            "supplants" => s.supplants = true,
            "timewarps" => s.timewarps = true,
            "compatibility" => (s.reboots, s.supplants, s.timewarps) = (true, true, true),
            "all-days" => s.all_days = true,
            "print-year" => s.year = true,
            "print-zeros" => s.zeros = true,
            "tw-leniency" => {
                s.leniency = bu_acct::atoi(value);
                if s.leniency < 0 {
                    return fail(err, "time warp leniency value has to be non-negative");
                }
            }
            "tw-suspicious" => {
                s.suspicious = bu_acct::atoi(value);
                if s.suspicious < 0 {
                    return fail(err, "time warp suspicious value has to be non-negative");
                }
            }
            "version" => {
                let _ = writeln!(out, "{}", bu_diag::version_line(NAME, env!("CARGO_PKG_VERSION")));
                return 0;
            }
            _ => {
                let _ = out.write_all(HELP.as_bytes());
                return 0;
            }
        }
    }
    if s.suspicious <= s.leniency {
        return fail(err, "time warp suspicious value has to greater than the time warp leniency value");
    }
    if files.is_empty() {
        files.push(OsStr::new(bu_utmp::HISTORY));
    }
    let mut ledger = Ledger {
        settings: &s,
        zone,
        out,
        sessions: Table::new(),
        totals: Table::new(),
        last: 0,
        day: None,
        old_time: None,
        file: Vec::new(),
        number: 0,
    };
    match total(&files, &mut ledger, now, err) {
        Ok(()) => 0,
        Err(Stop::Negative) => {
            let _ = out.flush();
            fail(err, "Possible overflow of time_t!  Can't continue.")
        }
        Err(Stop::Write(e)) => fail(err, format_args!("write error: {}", bu_diag::file_error(&e))),
    }
}

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    bu_sys::restore_sigpipe();
    let args: Vec<_> = argv.skip(1).collect();
    let mut out = BufWriter::new(bu_sys::Stdout);
    run(&args, &bu_utmp::zone(), bu_utmp::now(), &mut out, &mut io::stderr().lock()).into()
}

#[cfg(test)]
mod tests;
