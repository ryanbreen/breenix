use crate::{error_value, Result};
use bu_machine::klog::Control;
use bu_opt::{Arg::*, Spec};
use std::ffi::{OsStr, OsString};
use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

const TABLE: &[Spec] = &[
    Spec::new("clear", Some('C'), Flag),
    Spec::new("read-clear", Some('c'), Flag),
    Spec::new("console-off", Some('D'), Flag),
    Spec::new("show-delta", Some('d'), Flag),
    Spec::new("console-on", Some('E'), Flag),
    Spec::new("reltime", Some('e'), Flag),
    Spec::new("file", Some('F'), Required),
    Spec::new("facility", Some('f'), Required),
    Spec::new("human", Some('H'), Flag),
    Spec::new("json", Some('J'), Flag),
    Spec::new("kmsg-file", Some('K'), Required),
    Spec::new("kernel", Some('k'), Flag),
    Spec::new("color", Some('L'), Optional),
    Spec::new("level", Some('l'), Required),
    Spec::new("console-level", Some('n'), Required),
    Spec::new("noescape", None, Flag),
    Spec::new("nopager", Some('P'), Flag),
    Spec::new("force-prefix", Some('p'), Flag),
    Spec::new("raw", Some('r'), Flag),
    Spec::new("syslog", Some('S'), Flag),
    Spec::new("buffer-size", Some('s'), Required),
    Spec::new("ctime", Some('T'), Flag),
    Spec::new("since", None, Required),
    Spec::new("until", None, Required),
    Spec::new("notime", Some('t'), Flag),
    Spec::new("time-format", None, Required),
    Spec::new("userspace", Some('u'), Flag),
    Spec::new("follow", Some('w'), Flag),
    Spec::new("follow-new", Some('W'), Flag),
    Spec::new("decode", Some('x'), Flag),
    Spec::new("help", Some('h'), Flag),
    Spec::new("version", Some('V'), Flag),
];

// syslog(2) log levels and RFC 5424 section 6.2.1 facility order,
// with the short names used by dmesg(1) (see suite/golden/device.out).
pub const LEVELS: [&str; 8] = [
    "emerg", "alert", "crit", "err", "warn", "notice", "info", "debug",
];
pub const FAC: [&str; 24] = [
    "kern", "user", "mail", "daemon", "auth", "syslog", "lpr", "news", "uucp", "cron", "authpriv",
    "ftp", "ntp", "audit", "alert", "clock", "local0", "local1", "local2", "local3", "local4",
    "local5", "local6", "local7",
];

pub const HELP: &str = "Usage: dmesg [OPTIONS]
Read the kernel log or change its console settings.
  -C --clear             move the log's clear position to the end
  -c --read-clear        take a snapshot and clear it
  -D --console-off       silence the console
  -E --console-on        restore the saved console threshold
  -n --console-level N   set the threshold (1 through 8 or a level name)
  -w --follow            display stored messages and wait for more
  -W --follow-new        wait for future messages only
  -F --file FILE         read a saved syslog stream
  -K --kmsg-file FILE    read NUL-separated device records
  -S --syslog            query the kernel with syslog(2)
  -s --buffer-size SIZE  limit -S reads in bytes (minimum 4096, ignored with -c)
  -k --kernel            select kernel records
  -u --userspace         select records from other facilities
  -f --facility LIST     select comma-separated facilities
  -l --level LIST        select levels (err+ includes more severe, +err less)
     --since TIME        start at an absolute or relative date
     --until TIME        end at an absolute or relative date
  -T --ctime             print local dates and times
  -e --reltime           mark minute changes and intervening intervals
  -d --show-delta        show elapsed seconds between messages
  -t --notime            omit timestamps
     --time-format FMT   raw, ctime, reltime, iso or delta (repeatable)
  -H --human             relative timestamps, terminal colors and paging
  -P --nopager           write directly to stdout
  -L --color[=WHEN]      auto, always or never
  -x --decode            label facility and severity
  -r --raw               retain numeric priorities
  -p --force-prefix      label continuation lines of device records
     --noescape          pass unsafe bytes through, including terminal escapes
  -J --json              emit a JSON document
  -h --help              print this guide
  -V --version           show program version";

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Raw,
    Ctime,
    Rel,
    Iso,
    Delta,
}
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum Follow {
    #[default]
    Off,
    All,
    New,
}

#[derive(Default)]
pub struct Options<'a> {
    pub control: Option<Control>,
    pub clear: bool,
    pub syslog: bool,
    pub size: Option<usize>,
    pub file: Option<&'a Path>,
    pub device_file: bool,
    pub follow: Follow,
    pub since: Option<&'a OsStr>,
    pub until: Option<&'a OsStr>,
    pub formats: Vec<Format>,
    pub pager: bool,
    pub color: bool,
    pub raw: bool,
    pub json: bool,
    pub decode: bool,
    pub prefix: bool,
    pub noescape: bool,
    levels: Vec<usize>,
    facilities: Vec<usize>,
    kernel: bool,
    user: bool,
}

fn index(word: &[u8], names: &[&str]) -> Option<usize> {
    names
        .iter()
        .position(|s| s.as_bytes().eq_ignore_ascii_case(word))
        .or_else(|| {
            std::str::from_utf8(word)
                .ok()?
                .parse()
                .ok()
                .filter(|n: &usize| *n < names.len())
        })
}
fn console(word: &OsStr) -> Result<u8> {
    // dmesg(1) -n emerg includes level 0. Numeric thresholds are already
    // exclusive, as specified by syslog(2) CONSOLE_LEVEL.
    if word.as_bytes().iter().all(u8::is_ascii_digit) {
        if let Some(n @ 1..=8) = word.to_str().and_then(|s| s.parse::<u8>().ok()) {
            return Ok(n);
        }
    } else if let Some(n) = index(word.as_bytes(), &LEVELS) {
        return Ok(n as u8 + 1);
    }
    Err(error_value("unknown level '", word, "'"))
}
fn buffer_size(word: &OsStr) -> Result<usize> {
    let s = word.to_str().unwrap_or_default();
    let end = s.bytes().take_while(u8::is_ascii_digit).count();
    let (digits, suffix) = s.split_at(end);
    let scale = match suffix.to_ascii_lowercase().as_str() {
        "" => 1,
        "k" | "kib" => 1024,
        "m" | "mib" => 1024 * 1024,
        "g" | "gib" => 1024 * 1024 * 1024,
        "kb" => 1000,
        "mb" => 1_000_000,
        "gb" => 1_000_000_000,
        _ => 0,
    };
    digits
        .parse::<usize>()
        .ok()
        .and_then(|n| n.checked_mul(scale))
        .filter(|&n| n > 0 && n <= i32::MAX as usize)
        .ok_or_else(|| error_value("invalid buffer size argument: '", word, "'"))
}

impl<'a> Options<'a> {
    pub fn selected(&self, pri: usize) -> bool {
        let fac = pri / LEVELS.len();
        (self.levels.is_empty() || self.levels.contains(&(pri % LEVELS.len())))
            && (self.facilities.is_empty() || self.facilities.contains(&fac))
            && (self.kernel == self.user || self.kernel == (fac == 0))
    }

    pub fn parse(args: &'a [OsString], tty: bool) -> Result<Option<Self>> {
        use Format::*;
        let parsed = bu_opt::getopt_native(TABLE, args).map_err(|mut e| {
            e.push("\nTry 'dmesg --help' for more information.");
            e
        })?;
        let has = |name: &str| parsed.options.iter().any(|o| o.name == name);
        if has("help") || has("version") {
            bu_diag::stdout(|out| {
                if has("help") {
                    writeln!(
                        out,
                        "{HELP}\nLevels: {}\nFacilities: {}",
                        LEVELS.join(" "),
                        FAC.join(" ")
                    )
                } else {
                    writeln!(
                        out,
                        "{}",
                        bu_diag::version_line("dmesg", env!("CARGO_PKG_VERSION"))
                    )
                }
            })
            .map_err(|e| e.to_string())?;
            return Ok(None);
        }
        if !parsed.operands.is_empty() {
            return Err("unexpected argument".into());
        }
        // Check combinations before opening the device or changing state.
        for names in [
            "clear console-off console-on read-clear console-level raw",
            "raw decode",
            "file kmsg-file",
            "syslog follow follow-new",
        ] {
            if names.split_whitespace().filter(|n| has(n)).count() > 1 {
                return Err(format!(
                    "mutually exclusive arguments: --{}",
                    names.replace(' ', " --")
                )
                .into());
            }
        }
        let mut o = Self {
            clear: has("read-clear"),
            syslog: has("syslog"),
            device_file: has("kmsg-file"),
            kernel: has("kernel"),
            user: has("userspace"),
            json: has("json"),
            raw: has("raw"),
            prefix: has("force-prefix"),
            decode: has("decode"),
            noescape: has("noescape"),
            pager: tty
                && has("human")
                && !has("nopager")
                && !has("json")
                && !has("follow")
                && !has("follow-new"),
            ..Self::default()
        };
        let human = has("human");
        let delta = has("show-delta");
        let notime = has("notime");
        let mut color = None;
        for opt in parsed.options {
            let v = opt.value.unwrap_or_default();
            let mut fmt = None;
            match opt.name {
                "clear" => o.control = Some(Control::Clear),
                "console-off" => o.control = Some(Control::ConsoleOff),
                "console-on" => o.control = Some(Control::ConsoleOn),
                "console-level" => o.control = Some(Control::ConsoleLevel(console(v)?)),
                "file" | "kmsg-file" => o.file = Some(Path::new(v)),
                "follow" => o.follow = Follow::All,
                "follow-new" => o.follow = Follow::New,
                "buffer-size" => {
                    // Action 4 clears the entire snapshot, even for a short buffer.
                    let size = buffer_size(v)?;
                    if o.syslog && !o.clear {
                        o.size = Some(size.max(4096));
                    }
                }
                "since" => o.since = Some(v),
                "until" => o.until = Some(v),
                "level" | "facility" => {
                    for word in v.as_bytes().split(|&b| b == b',') {
                        if opt.name == "facility" {
                            o.facilities.push(index(word, &FAC).ok_or_else(|| {
                                error_value("unknown facility '", OsStr::from_bytes(word), "'")
                            })?);
                        } else {
                            let name = word
                                .strip_prefix(b"+")
                                .or_else(|| word.strip_suffix(b"+"))
                                .unwrap_or(word);
                            let n = index(name, &LEVELS).ok_or_else(|| {
                                error_value("unknown level '", OsStr::from_bytes(word), "'")
                            })?;
                            if word.starts_with(b"+") {
                                o.levels.extend(n..LEVELS.len());
                            } else if word.ends_with(b"+") {
                                o.levels.extend(0..=n);
                            } else {
                                o.levels.push(n);
                            }
                        }
                    }
                }
                "color" => {
                    color = Some(match opt.value.map(OsStr::as_bytes) {
                        None | Some(b"auto") => tty,
                        Some(b"always") => true,
                        Some(b"never") => false,
                        _ => return Err(error_value("unsupported color mode: '", v, "'")),
                    })
                }
                "ctime" => fmt = Some(Ctime),
                "reltime" => fmt = Some(Rel),
                "time-format" => {
                    fmt = Some(match v.as_bytes() {
                        b"raw" => Raw,
                        b"ctime" => Ctime,
                        b"reltime" => Rel,
                        b"iso" => Iso,
                        b"delta" => Delta,
                        _ => return Err(error_value("unknown time format: ", v, "")),
                    })
                }
                _ => (),
            }
            if let Some(f) = fmt {
                if !o.formats.contains(&f) {
                    o.formats.push(f);
                }
            }
        }
        if o.file.is_some() && (o.control.is_some() || o.clear)
            || o.clear && o.follow != Follow::Off
        {
            return Err("cannot combine log control with a file or follow mode".into());
        }
        if o.prefix && (o.syslog || o.clear || o.file.is_some() && !o.device_file) {
            return Err("only kmsg supports multi-line messages".into());
        }
        // Raw classic streams bypass per-record selection. JSON still parses them.
        if o.raw
            && !o.json
            && !o.device_file
            && (o.file.is_some() || o.syslog)
            && (o.kernel || o.user || !o.levels.is_empty() || !o.facilities.is_empty())
        {
            return Err("--raw can be used together with --level or --facility only when reading messages from /dev/kmsg".into());
        }
        o.color = !o.json
            && color.unwrap_or_else(|| {
                tty && std::env::var_os("NO_COLOR").is_none() && !colors_disabled()
            });
        if o.formats.is_empty() {
            o.formats.push(if human { Rel } else { Raw });
        }
        if delta && !o.formats.contains(&Delta) {
            o.formats.push(Delta);
        }
        if notime {
            o.formats.clear();
        }
        Ok(Some(o))
    }
}

// dmesg(1), COLORS. User configuration takes priority over system defaults.
fn colors_disabled() -> bool {
    let home = std::env::var_os("XDG_CONFIG_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|p| Path::new(&p).join(".config")));
    for dir in home.iter().map(|p| p.as_path()).chain([Path::new("/etc")]) {
        let base = dir.join("terminal-colors.d");
        for name in ["dmesg.disable", "dmesg.enable", "disable", "enable"] {
            if base.join(name).exists() {
                return name.ends_with("disable");
            }
        }
    }
    false
}

#[test]
fn size_only_limits_explicit_nonclearing_syslog_reads() {
    let limits = ["-s10", "-cs10", "-cSs10", "-Ss10", "-Ss16392"].map(|arg| {
        let args = [OsString::from(arg)];
        Options::parse(&args, false).unwrap().unwrap().size
    });
    assert_eq!(limits, [None, None, None, Some(4096), Some(16392)]);
}

#[test]
fn raw_priority_filters_require_device_records() {
    for input in ["-Flog", "-S"] {
        for filter in ["-lerr", "-fdaemon", "-k", "-u"] {
            let args = ["-r", input, filter].map(OsString::from);
            assert_eq!(
                Options::parse(&args, false).err().as_deref(),
                Some(OsStr::new("--raw can be used together with --level or --facility only when reading messages from /dev/kmsg"))
            );
        }
    }
    for input in ["-Klog", "-s100000"] {
        let args = ["-r", input, "-lerr"].map(OsString::from);
        let o = Options::parse(&args, false).unwrap().unwrap();
        assert!(o.selected(3) && !o.selected(6));
    }
}
