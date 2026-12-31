//! Specifiers of unit files, by "SPECIFIERS" of systemd.unit(5), and the names of signals and of exit statuses.
use std::path::Path;

use bu_unit::{unescape, Name};

/// What a specifier says about the machine, by its letter: `H`, `m`, `b`, `v`, `a`, and those of os-release(5).
pub type Facts<'a> = &'a dyn Fn(char) -> String;

/// `text` with its specifiers replaced, or the one that there is not.
pub fn expand(text: &str, name: &Name, file: Option<&Path>, facts: Facts) -> Result<String, String> {
    if !text.contains('%') { return Ok(text.into()); }
    let plain = |part: &str| unescape(part).and_then(|bytes| String::from_utf8(bytes).ok()).unwrap_or_else(|| part.into());
    let shown = |path: Option<&Path>| path.map_or(String::new(), |path| path.display().to_string());
    let instance = name.instance().unwrap_or("");
    let mut out = String::new();
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c != '%' { out.push(c); continue; }
        match chars.next() {
            None | Some('%') => out.push('%'),
            Some('n') => out += name.as_str(),
            Some('N') => out += name.stem(),
            Some('p') => out += name.prefix(),
            Some('P') => out += &plain(name.prefix()),
            Some('i') => out += instance,
            Some('I') => out += &plain(instance),
            Some('j') => out += name.last(),
            Some('J') => out += &plain(name.last()),
            Some('f') => out += &format!("/{}", plain(if instance.is_empty() { name.prefix() } else { instance }).trim_start_matches('/')),
            Some('y') => out += &shown(file),
            Some('Y') => out += &shown(file.and_then(Path::parent)),
            Some('d') => out += &format!("/run/credentials/{name}"),
            Some('D') => out += "/usr/share",
            Some('t') => out += "/run",
            Some('S') => out += "/var/lib",
            Some('C') => out += "/var/cache",
            Some('L') => out += "/var/log",
            Some('E') => out += "/etc",
            Some('T') => out += "/tmp",
            Some('V') => out += "/var/tmp",
            Some('u' | 'g') => out += "root",
            Some('U' | 'G') => out.push('0'),
            Some('h') => out += "/root",
            Some(c @ ('a' | 'A' | 'b' | 'B' | 'H' | 'l' | 'm' | 'M' | 'o' | 'q' | 's' | 'v' | 'w' | 'W')) => out += &facts(c),
            Some(_) => return Err(format!("Failed to resolve unit specifiers in '{text}': Invalid slot")),
        }
    }
    Ok(out)
}

const SIGNALS: [&str; 31] = [
    "HUP", "INT", "QUIT", "ILL", "TRAP", "ABRT", "BUS", "FPE", "KILL", "USR1", "SEGV", "USR2", "PIPE", "ALRM", "TERM", "STKFLT",
    "CHLD", "CONT", "STOP", "TSTP", "TTIN", "TTOU", "URG", "XCPU", "XFSZ", "VTALRM", "PROF", "WINCH", "IO", "PWR", "SYS",
];

/// The number of a signal by its name, with or without `SIG`, or by its number.
pub fn signal(text: &str) -> Option<i32> {
    if let Ok(number) = text.parse::<i32>() { return (1..=64).contains(&number).then_some(number); }
    let name = text.strip_prefix("SIG").unwrap_or(text);
    let number = SIGNALS.iter().position(|&known| known == name).map(|at| at as i32 + 1);
    let real_time = |prefix: &str, from: i32, way: i32| {
        let offset = name.strip_prefix(prefix)?;
        let offset = if offset.is_empty() { 0 } else { offset.trim_start_matches(['+', '-']).parse::<i32>().ok()? };
        (0..=30).contains(&offset).then_some(from + way * offset)
    };
    number.or_else(|| real_time("RTMIN", 34, 1)).or_else(|| real_time("RTMAX", 64, -1))
}

pub fn signal_name(number: i32) -> String {
    match SIGNALS.get((number - 1) as usize) {
        Some(name) => (*name).into(),
        None if number >= 34 => format!("RTMIN+{}", number - 34),
        None => number.to_string(),
    }
}

/// Names of exit statuses, by "PROCESS EXIT CODES" of systemd.exec(5).
const STATUSES: [(i32, &str); 70] = [
    (0, "SUCCESS"), (1, "FAILURE"), (2, "INVALIDARGUMENT"), (3, "NOTIMPLEMENTED"), (4, "NOPERMISSION"), (5, "NOTINSTALLED"),
    (6, "NOTCONFIGURED"), (7, "NOTRUNNING"), (64, "USAGE"), (65, "DATAERR"), (66, "NOINPUT"), (67, "NOUSER"), (68, "NOHOST"),
    (69, "UNAVAILABLE"), (70, "SOFTWARE"), (71, "OSERR"), (72, "OSFILE"), (73, "CANTCREAT"), (74, "IOERR"), (75, "TEMPFAIL"),
    (76, "PROTOCOL"), (77, "NOPERM"), (78, "CONFIG"), (200, "CHDIR"), (201, "NICE"), (202, "FDS"), (203, "EXEC"), (204, "MEMORY"),
    (205, "LIMITS"), (206, "OOM_ADJUST"), (207, "SIGNAL_MASK"), (208, "STDIN"), (209, "STDOUT"), (210, "CHROOT"), (211, "IOPRIO"),
    (212, "TIMERSLACK"), (213, "SECUREBITS"), (214, "SETSCHEDULER"), (215, "CPUAFFINITY"), (216, "GROUP"), (217, "USER"),
    (218, "CAPABILITIES"), (219, "CGROUP"), (220, "SETSID"), (221, "CONFIRM"), (222, "STDERR"), (224, "PAM"), (225, "NETWORK"),
    (226, "NAMESPACE"), (227, "NO_NEW_PRIVILEGES"), (228, "SECCOMP"), (229, "SELINUX_CONTEXT"), (230, "PERSONALITY"),
    (231, "APPARMOR"), (232, "ADDRESS_FAMILIES"), (233, "RUNTIME_DIRECTORY"), (235, "CHOWN"), (236, "SMACK_PROCESS_LABEL"),
    (237, "KEYRING"), (238, "STATE_DIRECTORY"), (239, "CACHE_DIRECTORY"), (240, "LOGS_DIRECTORY"), (241, "CONFIGURATION_DIRECTORY"),
    (242, "NUMA_POLICY"), (243, "CREDENTIALS"), (244, "BPF"), (245, "KSM"), (246, "EXCEPTION"), (247, "OPEN_FILES"), (255, "EXCEPTION"),
];

/// `3/NOTIMPLEMENTED`, or `N/n/a` for a number without a name.
pub fn status(number: i32) -> String {
    let name = STATUSES.iter().find(|(known, _)| *known == number).map_or("n/a", |(_, name)| name);
    format!("{number}/{name}")
}

pub fn status_number(text: &str) -> Option<i32> {
    let number = text.parse().ok().filter(|number| (0..=255).contains(number));
    number.or_else(|| STATUSES.iter().find(|(_, name)| *name == text).map(|(number, _)| *number))
}
