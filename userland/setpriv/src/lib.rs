//! setpriv(1): show the privileges of a process, or run a program with others.
//!
//! The options, their effects, and the messages follow util-linux 2.41.5's
//! setpriv(1) manual and its behavior as a black box. The kernel interfaces
//! are capabilities(7), prctl(2), landlock(7), and seccomp(2). A change that
//! the kernel refuses is an error, and the program does not run.
#![forbid(unsafe_code)]
use bu_intarg::{decimal, message, Bad};
use bu_opt::{Arg::*, OptionValue, Spec};
use bu_privilege::{Accounts, User};
use bu_sys::privilege::{Capabilities, Instruction};
use std::{
    ffi::{OsStr, OsString},
    fs::File,
    io::{self, Write},
    os::unix::ffi::OsStrExt,
    path::Path,
    process::ExitCode,
};

const NAME: &str = "setpriv";
/// The exit status when a requested change fails.
const REFUSED: u8 = 127;

const TABLE: &[Spec] = &[
    Spec::new("dump", Some('d'), Flag),
    Spec::new("nnp", None, Flag),
    Spec::new("no-new-privs", None, Flag),
    Spec::new("inh-caps", None, Required),
    Spec::new("ambient-caps", None, Required),
    Spec::new("list-caps", None, Flag),
    Spec::new("ruid", None, Required),
    Spec::new("euid", None, Required),
    Spec::new("rgid", None, Required),
    Spec::new("egid", None, Required),
    Spec::new("reuid", None, Required),
    Spec::new("regid", None, Required),
    Spec::new("clear-groups", None, Flag),
    Spec::new("keep-groups", None, Flag),
    Spec::new("init-groups", None, Flag),
    Spec::new("groups", None, Required),
    Spec::new("bounding-set", None, Required),
    Spec::new("securebits", None, Required),
    Spec::new("pdeathsig", None, Required),
    Spec::new("ptracer", None, Required),
    Spec::new("selinux-label", None, Required),
    Spec::new("apparmor-profile", None, Required),
    Spec::new("landlock-access", None, Required),
    Spec::new("landlock-rule", None, Required),
    Spec::new("seccomp-filter", None, Required),
    Spec::new("reset-env", None, Flag),
    Spec::new("help", Some('h'), Flag),
    Spec::new("version", Some('V'), Flag),
];

const HELP: &str = "
Usage:
 setpriv [options] PROGRAM [ARGUMENT]...
 setpriv --dump

Run a program with other privileges, or show the current ones.

Options:
 -d, --dump                    show the current privileges; repeat for more
     --list-caps               list the capabilities

     --ruid USER               set the real user ID
     --euid USER               set the effective user ID
     --reuid USER              set both user IDs
     --rgid GROUP              set the real group ID
     --egid GROUP              set the effective group ID
     --regid GROUP             set both group IDs
     --groups GROUP,...        set the supplementary groups
     --clear-groups            have no supplementary groups
     --keep-groups             keep the supplementary groups
     --init-groups             use the supplementary groups of the user

     --inh-caps CAPS           change the inheritable capabilities
     --ambient-caps CAPS       change the ambient capabilities
     --bounding-set CAPS       change the capability bounding set
     --securebits BITS         change the securebits
     --no-new-privs, --nnp     let no program gain privileges
     --pdeathsig keep|clear|SIGNAL
                               the signal to get when the parent dies
     --ptracer PID|any|none    who may trace the program under Yama
     --selinux-label LABEL     run in this SELinux context
     --apparmor-profile NAME   run under this AppArmor profile
     --landlock-access ACCESS  deny these file system accesses
     --landlock-rule RULE      allow some of them beneath a path
     --seccomp-filter FILE     load this system call filter
     --reset-env               start with a clean environment

 -h, --help                    show this help and exit
 -V, --version                 show the version and exit

CAPS and BITS are lists such as +chown,-kill or -all.

Landlock accesses:
 fs, or fs: and a list of: execute, write-file, read-file, read-dir,
 remove-dir, remove-file, make-char, make-dir, make-reg, make-sock, make-fifo,
 make-block, make-sym, refer, truncate
Landlock rules:
 path-beneath:ACCESS,...:PATH

See setpriv(1).
";

/// capabilities(7), in the order of their numbers.
const CAPABILITIES: [&str; 41] = [
    "chown", "dac_override", "dac_read_search", "fowner", "fsetid", "kill", "setgid", "setuid", "setpcap",
    "linux_immutable", "net_bind_service", "net_broadcast", "net_admin", "net_raw", "ipc_lock", "ipc_owner",
    "sys_module", "sys_rawio", "sys_chroot", "sys_ptrace", "sys_pacct", "sys_admin", "sys_boot", "sys_nice",
    "sys_resource", "sys_time", "sys_tty_config", "mknod", "lease", "audit_write", "audit_control", "setfcap",
    "mac_override", "mac_admin", "syslog", "wake_alarm", "block_suspend", "audit_read", "perfmon", "bpf",
    "checkpoint_restore",
];

/// The securebits of capabilities(7), from bit 0 on.
const SECUREBITS: [&str; 6] =
    ["noroot", "noroot_locked", "no_setuid_fixup", "no_setuid_fixup_locked", "keep_caps", "keep_caps_locked"];
const KEEP_CAPS: u32 = 1 << 4;

/// The file system accesses of landlock(7), from bit 0 on.
const ACCESSES: [&str; 15] = [
    "execute", "write-file", "read-file", "read-dir", "remove-dir", "remove-file", "make-char", "make-dir",
    "make-reg", "make-sock", "make-fifo", "make-block", "make-sym", "refer", "truncate",
];

/// The two capability sets that have one system call per capability.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Set {
    Bounding,
    Ambient,
}

/// What the command asks of the system.
pub trait Kernel: Accounts {
    fn ids(&mut self, group: bool) -> io::Result<[u32; 3]>;
    fn set_ids(&mut self, group: bool, ids: [u32; 3]) -> io::Result<()>;
    fn supplementary(&mut self) -> io::Result<Vec<u32>>;
    fn set_supplementary(&mut self, groups: &[u32]) -> io::Result<()>;
    fn no_new_privs(&mut self) -> io::Result<bool>;
    fn set_no_new_privs(&mut self) -> io::Result<()>;
    fn keep_capabilities(&mut self) -> io::Result<()>;
    fn capabilities(&mut self) -> io::Result<Capabilities>;
    fn set_capabilities(&mut self, sets: Capabilities) -> io::Result<()>;
    /// Whether a set holds a capability; an error if the kernel lacks it.
    fn holds(&mut self, set: Set, capability: u32) -> io::Result<bool>;
    fn drop_bounding(&mut self, capability: u32) -> io::Result<()>;
    fn set_ambient(&mut self, capability: u32, on: bool) -> io::Result<()>;
    fn securebits(&mut self) -> io::Result<u32>;
    fn set_securebits(&mut self, bits: u32) -> io::Result<()>;
    fn death_signal(&mut self) -> io::Result<i32>;
    fn set_death_signal(&mut self, signal: i32) -> io::Result<()>;
    fn set_tracer(&mut self, pid: i32) -> io::Result<()>;
    fn selinux(&mut self) -> io::Result<bool>;
    fn apparmor(&mut self) -> bool;
    /// The SELinux context the next program runs in.
    fn set_label(&mut self, label: &OsStr) -> io::Result<()>;
    /// Open a file or directory that a landlock rule names.
    fn open(&mut self, path: &OsStr) -> io::Result<File>;
    /// Deny file accesses, except those allowed beneath a path. The error says
    /// which step failed.
    fn landlock(&mut self, denied: u64, allowed: &[(u64, File)]) -> Result<(), (&'static str, io::Error)>;
    fn read(&mut self, path: &OsStr) -> io::Result<Vec<u8>>;
    fn filter(&mut self, program: &[Instruction]) -> io::Result<()>;
    /// TERM, which --reset-env keeps, if it is set.
    fn terminal(&mut self) -> Option<OsString>;
    /// Whether /bin is a link into /usr.
    fn merged(&mut self) -> bool;
    /// Replace this process, with its environment or a new one, searching
    /// that environment's PATH; return only on failure.
    fn exec(&mut self, words: &[&OsStr], environment: Option<&[(OsString, OsString)]>) -> io::Error;
}

struct System;
impl Accounts for System {
    fn user(&self, name: &OsStr) -> Option<User> {
        bu_privilege::System.user(name)
    }
    fn user_by_id(&self, uid: u32) -> Option<User> {
        bu_privilege::System.user_by_id(uid)
    }
    fn group(&self, name: &OsStr) -> Option<u32> {
        bu_privilege::System.group(name)
    }
    fn groups(&self, user: &User) -> io::Result<Vec<u32>> {
        bu_privilege::System.groups(user)
    }
}
impl Kernel for System {
    fn ids(&mut self, group: bool) -> io::Result<[u32; 3]> {
        bu_sys::privilege::ids(group)
    }
    fn set_ids(&mut self, group: bool, [real, effective, saved]: [u32; 3]) -> io::Result<()> {
        if group {
            bu_sys::process::setresgid(real, effective, saved)
        } else {
            bu_sys::process::setresuid(real, effective, saved)
        }
    }
    fn supplementary(&mut self) -> io::Result<Vec<u32>> {
        bu_sys::privilege::groups()
    }
    fn set_supplementary(&mut self, groups: &[u32]) -> io::Result<()> {
        bu_sys::process::setgroups(groups)
    }
    fn no_new_privs(&mut self) -> io::Result<bool> {
        bu_sys::privilege::no_new_privs()
    }
    fn set_no_new_privs(&mut self) -> io::Result<()> {
        bu_sys::privilege::set_no_new_privs()
    }
    fn keep_capabilities(&mut self) -> io::Result<()> {
        bu_sys::privilege::keep_capabilities(true)
    }
    fn capabilities(&mut self) -> io::Result<Capabilities> {
        bu_sys::privilege::capabilities()
    }
    fn set_capabilities(&mut self, sets: Capabilities) -> io::Result<()> {
        bu_sys::privilege::set_capabilities(sets)
    }
    fn holds(&mut self, set: Set, capability: u32) -> io::Result<bool> {
        match set {
            Set::Bounding => bu_sys::privilege::bounding(capability),
            Set::Ambient => bu_sys::privilege::ambient(capability),
        }
    }
    fn drop_bounding(&mut self, capability: u32) -> io::Result<()> {
        bu_sys::privilege::drop_bounding(capability)
    }
    fn set_ambient(&mut self, capability: u32, on: bool) -> io::Result<()> {
        bu_sys::privilege::set_ambient(capability, on)
    }
    fn securebits(&mut self) -> io::Result<u32> {
        bu_sys::privilege::securebits()
    }
    fn set_securebits(&mut self, bits: u32) -> io::Result<()> {
        bu_sys::privilege::set_securebits(bits)
    }
    fn death_signal(&mut self) -> io::Result<i32> {
        bu_sys::privilege::death_signal()
    }
    fn set_death_signal(&mut self, signal: i32) -> io::Result<()> {
        bu_sys::privilege::set_death_signal(signal)
    }
    fn set_tracer(&mut self, pid: i32) -> io::Result<()> {
        bu_sys::privilege::set_tracer(pid)
    }
    fn selinux(&mut self) -> io::Result<bool> {
        bu_privilege::selinux()
    }
    fn apparmor(&mut self) -> bool {
        Path::new("/sys/kernel/security/apparmor").exists()
    }
    fn set_label(&mut self, label: &OsStr) -> io::Result<()> {
        bu_privilege::set_label(label.as_bytes())
    }
    fn open(&mut self, path: &OsStr) -> io::Result<File> {
        let mut options = File::options();
        options.read(true);
        // A rule needs only the place, which may not be readable.
        #[cfg(target_os = "linux")]
        {
            // The rust-lang libc crate's O_PATH.
            const O_PATH: i32 = 0o10000000;
            std::os::unix::fs::OpenOptionsExt::custom_flags(&mut options, O_PATH);
        }
        options.open(path)
    }
    fn landlock(&mut self, denied: u64, allowed: &[(u64, File)]) -> Result<(), (&'static str, io::Error)> {
        let rules = bu_sys::privilege::Ruleset::new(denied).map_err(|e| ("landlock_create_ruleset failed", e))?;
        for (access, beneath) in allowed {
            rules.allow(*access, beneath).map_err(|e| ("adding landlock rule failed", e))?;
        }
        rules.enforce().map_err(|e| ("landlock_restrict_self failed", e))
    }
    fn read(&mut self, path: &OsStr) -> io::Result<Vec<u8>> {
        std::fs::read(path)
    }
    fn filter(&mut self, program: &[Instruction]) -> io::Result<()> {
        bu_sys::privilege::filter_system_calls(program)
    }
    fn terminal(&mut self) -> Option<OsString> {
        std::env::var_os("TERM")
    }
    fn merged(&mut self) -> bool {
        Path::new("/bin").is_symlink()
    }
    fn exec(&mut self, words: &[&OsStr], environment: Option<&[(OsString, OsString)]>) -> io::Error {
        use bu_sys::shell::Environment;
        environment.map_or_else(Environment::current, Environment::new).exec(words)
    }
}

/// A list of additions to a set of bits and removals from it, in order.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Edit {
    on: u64,
    off: u64,
}
impl Edit {
    fn add(&mut self, bits: u64, on: bool) {
        let (to, from) = if on { (&mut self.on, &mut self.off) } else { (&mut self.off, &mut self.on) };
        *to |= bits;
        *from &= !bits;
    }
    fn apply(self, bits: u64) -> u64 {
        (bits | self.on) & !self.off
    }
    /// A comma-separated list of +NAME and -NAME.
    fn parse(list: &OsStr, bad: &str, bits: impl Fn(&str, bool) -> Result<u64, String>) -> Result<Self, String> {
        let mut edit = Self::default();
        for item in list.to_string_lossy().split(',') {
            let (name, on) = match (item.strip_prefix('+'), item.strip_prefix('-')) {
                (Some(name), _) => (name, true),
                (_, Some(name)) => (name, false),
                _ => return Err(bad.into()),
            };
            edit.add(bits(name, on)?, on);
        }
        Ok(edit)
    }
}

fn capabilities(list: &OsStr, count: u32) -> Result<Edit, String> {
    Edit::parse(list, "bad capability string", |name, _| {
        if name == "all" {
            return Ok((1 << count) - 1);
        }
        let known = |known: &&str| known.eq_ignore_ascii_case(name);
        // cap_N is the capability with that number.
        let number = || {
            let digits = name.get(..4).filter(|cap| cap.eq_ignore_ascii_case("cap_")).map(|_| &name[4..])?;
            digits.bytes().all(|b| b.is_ascii_digit()).then(|| digits.parse().ok())?
        };
        let found = CAPABILITIES.iter().position(known).or_else(number);
        let found = found.filter(|&bit| bit < count as usize);
        found.map(|bit| 1 << bit).ok_or_else(|| format!("unknown capability \"{name}\""))
    })
}

fn securebits(list: &OsStr) -> Result<Edit, String> {
    Edit::parse(list, "bad securebits string", |name, on| match name {
        "all" if on => Err("+all securebits is not allowed".into()),
        "all" => Ok((1 << SECUREBITS.len()) - 1),
        "keep_caps" => Err("adjusting keep_caps does not make sense".into()),
        name => {
            let bit = SECUREBITS.iter().position(|known| *known == name);
            bit.map(|bit| 1 << bit).ok_or_else(|| "unrecognized securebit".into())
        }
    })
}

/// A list of landlock accesses. An empty one means all of them.
fn accesses(list: &str) -> Result<u64, String> {
    if list.is_empty() {
        return Ok((1 << ACCESSES.len()) - 1);
    }
    let error = || format!("could not parse landlock fs access: {list}");
    let mut bits = 0;
    for name in list.split(',') {
        // A name may be cut short, as an option may.
        let mut found = ACCESSES.iter().enumerate().filter(|(_, known)| known.starts_with(name));
        let exact = ACCESSES.iter().position(|known| *known == name);
        let bit = match (exact, found.next(), found.next()) {
            (Some(bit), ..) => bit,
            (None, Some((bit, _)), None) if !name.is_empty() => bit,
            _ => return Err(error()),
        };
        bits |= 1 << bit;
    }
    Ok(bits)
}

/// What to do about the signal for the parent's death.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Death {
    Keep,
    Set(i32),
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Groups {
    Keep,
    Init,
    Set(Vec<u32>),
}

/// The changes the options ask for.
#[derive(Default)]
struct Plan<'a> {
    ruid: Option<u32>,
    euid: Option<u32>,
    rgid: Option<u32>,
    egid: Option<u32>,
    groups: Option<Groups>,
    /// The option that gave the groups.
    groups_option: &'static str,
    no_new_privs: bool,
    inheritable: Option<Edit>,
    ambient: Option<Edit>,
    bounding: Option<Edit>,
    securebits: Option<Edit>,
    death: Option<Death>,
    tracer: Option<i32>,
    label: Option<&'a OsStr>,
    profile: Option<&'a OsStr>,
    landlock: u64,
    rules: Vec<(u64, File)>,
    filter: Option<&'a OsStr>,
    reset: bool,
}

/// Store the value of an option that may be given once.
fn once<T>(slot: &mut Option<T>, value: T, name: &str) -> Result<(), String> {
    match slot.replace(value) {
        Some(_) => Err(format!("duplicate --{name} option")),
        None => Ok(()),
    }
}

/// A user or group ID option. The reference takes -1 and goes on without the
/// change; here a number that is not an ID is refused.
fn id(name: &str, text: &OsStr, find: impl Fn(&OsStr) -> Result<u32, Bad>) -> Result<u32, String> {
    find(text).map_err(|bad| message(&format!("failed to parse {name}"), text, bad))
}

impl<'a> Plan<'a> {
    fn new(options: &[OptionValue<'a>], count: u32, kernel: &mut dyn Kernel) -> Result<Self, String> {
        let mut plan = Plan::default();
        for option in options {
            let value = option.value.unwrap_or_default();
            plan.option(option.name, value, count, kernel)?;
        }
        Ok(plan)
    }

    fn option(&mut self, name: &'static str, value: &'a OsStr, count: u32, kernel: &mut dyn Kernel) -> Result<(), String> {
        match name {
            "ruid" | "euid" | "reuid" | "rgid" | "egid" | "regid" => {
                let group = name.ends_with("gid");
                let (real, effective, kind) = if group {
                    (&mut self.rgid, &mut self.egid, "gid")
                } else {
                    (&mut self.ruid, &mut self.euid, "uid")
                };
                let both = name.starts_with("re");
                let (sets_real, sets_effective) = (both || name.starts_with('r'), both || name.starts_with('e'));
                if both && (real.is_some() || effective.is_some()) {
                    return Err(format!("duplicate r{kind} or e{kind}"));
                }
                if sets_real && real.is_some() || sets_effective && effective.is_some() {
                    return Err(format!("duplicate {name}"));
                }
                let found = id(name, value, |text| {
                    if group { bu_privilege::gid(kernel, text) } else { bu_privilege::uid(kernel, text) }
                })?;
                if sets_real {
                    *real = Some(found);
                }
                if sets_effective {
                    *effective = Some(found);
                }
            }
            "clear-groups" | "keep-groups" | "init-groups" | "groups" => {
                let wanted = match name {
                    "clear-groups" => Groups::Set(Vec::new()),
                    "keep-groups" => Groups::Keep,
                    "init-groups" => Groups::Init,
                    _ => {
                        let group = |text: &[u8]| {
                            let text = OsStr::from_bytes(text);
                            bu_privilege::gid(kernel, text)
                                .map_err(|bad| message("Invalid supplementary group id", text, bad))
                        };
                        Groups::Set(value.as_bytes().split(|&b| b == b',').map(group).collect::<Result<_, _>>()?)
                    }
                };
                if self.groups.is_some() && self.groups_option != name {
                    return Err("mutually exclusive arguments: --clear-groups --keep-groups --init-groups --groups".into());
                }
                self.groups_option = name;
                once(&mut self.groups, wanted, name)?;
            }
            "nnp" | "no-new-privs" => {
                if std::mem::replace(&mut self.no_new_privs, true) {
                    return Err("duplicate --no-new-privs option".into());
                }
            }
            "inh-caps" => once(&mut self.inheritable, capabilities(value, count)?, name)?,
            "ambient-caps" => once(&mut self.ambient, capabilities(value, count)?, name)?,
            "bounding-set" => once(&mut self.bounding, capabilities(value, count)?, name)?,
            "securebits" => once(&mut self.securebits, securebits(value)?, name)?,
            "pdeathsig" => {
                let wanted = match value.as_bytes() {
                    b"keep" => Death::Keep,
                    b"clear" => Death::Set(0),
                    _ => bu_privilege::signal_number(value)
                        .map(Death::Set)
                        .ok_or_else(|| format!("unknown signal: {}", value.to_string_lossy()))?,
                };
                once(&mut self.death, wanted, name)?;
            }
            "ptracer" => {
                let wanted = match value.as_bytes() {
                    b"any" => -1,
                    b"none" => 0,
                    _ => decimal(value, 1, i32::MAX.into())
                        .map_err(|bad| message("failed to parse ptracer pid", value, bad))? as i32,
                };
                once(&mut self.tracer, wanted, name)?;
            }
            "selinux-label" => once(&mut self.label, value, name)?,
            "apparmor-profile" => once(&mut self.profile, value, name)?,
            "landlock-access" => {
                let text = value.to_string_lossy();
                let list = match text.strip_prefix("fs") {
                    Some("") => Some(""),
                    Some(rest) => rest.strip_prefix(':'),
                    None => None,
                };
                let list = list.ok_or_else(|| format!("could not parse landlock access: {text}"))?;
                self.landlock |= accesses(list)?;
            }
            "landlock-rule" => {
                let bytes = value.as_bytes();
                let rest = bytes.strip_prefix(b"path-beneath:");
                let split = rest.and_then(|rest| Some((rest, rest.iter().position(|&b| b == b':')?)));
                let Some((rest, colon)) = split else {
                    return Err(format!("invalid landlock rule: {}", value.to_string_lossy()));
                };
                let access = accesses(&String::from_utf8_lossy(&rest[..colon]))?;
                let path = OsStr::from_bytes(&rest[colon + 1..]);
                let file = kernel.open(path).map_err(|e| {
                    format!("could not open file for landlock: {}: {}", path.to_string_lossy(), bu_diag::file_error(&e))
                })?;
                self.rules.push((access, file));
            }
            "seccomp-filter" => once(&mut self.filter, value, name)?,
            _ => self.reset = true,
        }
        Ok(())
    }

    /// Check what the options need from each other, and find the groups of
    /// --init-groups.
    fn check(&mut self, kernel: &mut dyn Kernel) -> Result<(), String> {
        if (self.rgid.is_some() || self.egid.is_some()) && self.groups.is_none() {
            return Err(
                "--[re]gid requires --keep-groups, --clear-groups, --init-groups, or --groups".into(),
            );
        }
        if self.groups == Some(Groups::Init) {
            let uid = self.ruid.ok_or("--init-groups requires --ruid or --reuid")?;
            let user = kernel.user_by_id(uid).ok_or_else(|| {
                format!("uid {uid} not found, --init-groups requires an user that can be found on the system")
            })?;
            let groups = kernel.groups(&user);
            self.groups = Some(Groups::Set(groups.map_err(|e| failure("cannot read the groups of the user", &e))?));
        }
        Ok(())
    }

    fn set_ids(&self, group: bool, kernel: &mut dyn Kernel) -> Result<(), String> {
        let (real, effective, call) = if group {
            (self.rgid, self.egid, "setresgid failed")
        } else {
            (self.ruid, self.euid, "setresuid failed")
        };
        if real.is_none() && effective.is_none() {
            return Ok(());
        }
        let failed = |e: io::Error| failure(call, &e);
        let [old_real, old_effective, _] = kernel.ids(group).map_err(failed)?;
        let effective = effective.unwrap_or(old_effective);
        kernel.set_ids(group, [real.unwrap_or(old_real), effective, effective]).map_err(failed)
    }

    fn set_groups(&self, kernel: &mut dyn Kernel) -> Result<(), String> {
        match &self.groups {
            Some(Groups::Set(groups)) => {
                kernel.set_supplementary(groups).map_err(|e| failure("setgroups failed", &e))
            }
            _ => Ok(()),
        }
    }

    /// Make the changes, in an order in which none takes away what a later one
    /// needs.
    fn apply(&self, count: u32, kernel: &mut dyn Kernel) -> Result<(), String> {
        const ACTIVATE: &str = "activate capabilities";
        const CAPABILITIES: &str = "apply capabilities";
        // Read the filter while this process may still read its file.
        let mut filter = None;
        if let Some(path) = self.filter {
            let bytes = kernel.read(path);
            let bytes = bytes.map_err(|e| failure(&format!("cannot open {}", path.to_string_lossy()), &e))?;
            let steps = bytes.chunks_exact(8);
            if !steps.remainder().is_empty() {
                return Err("invalid filter".into());
            }
            filter = Some(steps.map(|step| Instruction::from_bytes(step.try_into().unwrap())).collect::<Vec<_>>());
        }
        // A process without the right to change its own system calls or file
        // accesses may still limit them once it cannot gain privileges.
        if self.no_new_privs || self.filter.is_some() || self.landlock != 0 {
            kernel.set_no_new_privs().map_err(|e| failure("disallow granting new privileges failed", &e))?;
        }
        if let Some(label) = self.label {
            if !kernel.selinux().map_err(|e| failure("cannot tell whether SELinux is running", &e))? {
                return Err("SELinux is not running".into());
            }
            kernel.set_label(label).map_err(|e| failure("cannot set the SELinux label", &e))?;
        }
        if self.profile.is_some() {
            let running = kernel.apparmor();
            return Err(if running { "this build cannot set an AppArmor profile" } else { "AppArmor is not running" }.into());
        }
        let death = match self.death {
            Some(Death::Keep) => Some(kernel.death_signal().map_err(|e| failure("failed to get parent death signal", &e))?),
            Some(Death::Set(signal)) => Some(signal),
            None => None,
        };
        if let Some(pid) = self.tracer {
            kernel.set_tracer(pid).map_err(|e| failure("set ptracer", &e))?;
        }
        // The user ID goes first when the capabilities outlast it. Where the
        // kernel cannot keep them, the change of user has to come last.
        let kept = (self.ruid.is_some() || self.euid.is_some()) && kernel.keep_capabilities().is_ok();
        if kept {
            self.set_ids(false, kernel)?;
            let sets = kernel.capabilities().map_err(|e| failure(ACTIVATE, &e))?;
            let sets = Capabilities { effective: sets.permitted, ..sets };
            kernel.set_capabilities(sets).map_err(|e| failure(ACTIVATE, &e))?;
        }
        self.set_ids(true, kernel)?;
        self.set_groups(kernel)?;
        if let Some(edit) = self.securebits {
            let old = kernel.securebits().map_err(|e| failure("getting process secure bits failed", &e))?;
            let new = edit.apply(old.into()) as u32 & !KEEP_CAPS | old & KEEP_CAPS;
            kernel.set_securebits(new).map_err(|e| failure("set process securebits failed", &e))?;
        }
        if let Some(edit) = self.bounding {
            const FAILED: &str = "apply bounding set";
            for bit in 0..count {
                let on = kernel.holds(Set::Bounding, bit).map_err(|e| failure(FAILED, &e))?;
                if on && edit.off & 1 << bit != 0 {
                    kernel.drop_bounding(bit).map_err(|e| failure(FAILED, &e))?;
                }
            }
        }
        if let Some(edit) = self.inheritable {
            let sets = kernel.capabilities().map_err(|e| failure(CAPABILITIES, &e))?;
            let sets = Capabilities { inheritable: edit.apply(sets.inheritable), ..sets };
            kernel.set_capabilities(sets).map_err(|e| failure(CAPABILITIES, &e))?;
        }
        if let Some(edit) = self.ambient {
            for bit in 0..count {
                let on = kernel.holds(Set::Ambient, bit).map_err(|e| failure(CAPABILITIES, &e))?;
                if on && edit.off & 1 << bit != 0 {
                    kernel.set_ambient(bit, false).map_err(|e| failure(CAPABILITIES, &e))?;
                }
                if !on && edit.on & 1 << bit != 0 {
                    // Only a capability that is both permitted and inheritable
                    // can be ambient. The program runs without the others, as
                    // the reference has it.
                    let _ = kernel.set_ambient(bit, true);
                }
            }
        }
        if !kept {
            self.set_ids(false, kernel)?;
        }
        // A change of user clears the signal, so it comes after.
        if let Some(signal) = death {
            kernel.set_death_signal(signal).map_err(|e| failure("set pdeathsig failed", &e))?;
        }
        if self.landlock != 0 {
            kernel.landlock(self.landlock, &self.rules).map_err(|(step, e)| failure(step, &e))?;
        }
        if let Some(steps) = filter {
            kernel.filter(&steps).map_err(|e| failure("Could not load seccomp filter", &e))?;
        }
        Ok(())
    }

    /// The environment of --reset-env: TERM, and what login(1) sets.
    fn environment(&self, kernel: &mut dyn Kernel) -> Vec<(OsString, OsString)> {
        let user = self.ruid.and_then(|uid| kernel.user_by_id(uid));
        let user = user.or_else(|| {
            let [real, ..] = kernel.ids(false).ok()?;
            kernel.user_by_id(real)
        });
        let mut entries: Vec<(OsString, OsString)> = Vec::new();
        entries.extend(kernel.terminal().map(|value| ("TERM".into(), value)));
        let root = user.as_ref().is_some_and(|user| user.uid == 0);
        let shell = user.as_ref().map(|user| user.shell.clone()).filter(|shell| !shell.is_empty());
        entries.push(("SHELL".into(), shell.unwrap_or_else(|| "/bin/sh".into())));
        if let Some(User { name, home, .. }) = user {
            entries.extend([("HOME".into(), home), ("USER".into(), name.clone()), ("LOGNAME".into(), name)]);
        }
        // Each place is searched once where /bin is a link into /usr.
        let path = match (root, kernel.merged()) {
            (true, true) => "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin",
            (true, false) => "/usr/local/sbin:/usr/local/bin:/sbin:/bin:/usr/sbin:/usr/bin",
            (false, true) => "/usr/local/bin:/usr/bin",
            (false, false) => "/usr/local/bin:/bin:/usr/bin",
        };
        entries.push(("PATH".into(), path.into()));
        entries
    }
}

fn failure(action: &str, error: &io::Error) -> String {
    format!("{action}: {}", bu_diag::file_error(error))
}

/// How many capabilities the kernel has: the first number it does not know,
/// for which PR_CAPBSET_READ(2const) gives EINVAL. After any other error the
/// ones past it are unknown. A kernel without the call gets all the names, and
/// refuses their use itself.
fn count(kernel: &mut dyn Kernel) -> io::Result<u32> {
    // errno(3): the same number on every host here.
    const EINVAL: i32 = 22;
    for bit in 0..63 {
        match kernel.holds(Set::Bounding, bit) {
            Ok(_) => {}
            Err(e) if bit == 0 && (e.raw_os_error() == Some(EINVAL) || e.kind() == io::ErrorKind::Unsupported) => {
                return Ok(CAPABILITIES.len() as u32);
            }
            Err(e) if e.raw_os_error() == Some(EINVAL) => return Ok(bit),
            Err(e) => return Err(e),
        }
    }
    Ok(63)
}

fn capability_name(bit: u32) -> String {
    CAPABILITIES.get(bit as usize).map_or_else(|| format!("cap_{bit}"), |name| (*name).into())
}

fn names(bits: u64, name: impl Fn(u32) -> String) -> String {
    let names: Vec<_> = (0..64).filter(|bit| bits & 1 << bit != 0).map(name).collect();
    if names.is_empty() { "[none]".into() } else { names.join(",") }
}

/// Show the state of this process. A value that cannot be read is shown as
/// unknown, and is an error.
fn dump(level: usize, count: u32, kernel: &mut dyn Kernel, out: &mut dyn Write, err: &mut dyn Write) -> io::Result<u8> {
    let mut status = 0;
    let mut show = |label: &str, value: io::Result<String>| {
        let value = value.unwrap_or_else(|e| {
            let _ = writeln!(err, "{NAME}: {}", failure(&format!("cannot read '{label}'"), &e));
            status = 1;
            "[unknown]".into()
        });
        writeln!(out, "{label}: {value}")
    };
    for (group, labels) in [(false, ["uid", "euid", "suid"]), (true, ["gid", "egid", "sgid"])] {
        let shown = if level > 2 { 3 } else { 2 };
        for (index, label) in labels.into_iter().enumerate().take(shown) {
            show(label, kernel.ids(group).map(|ids| ids[index].to_string()))?;
        }
    }
    let groups = kernel.supplementary().map(|groups| {
        let groups: Vec<_> = groups.iter().map(u32::to_string).collect();
        if groups.is_empty() { "[none]".into() } else { groups.join(",") }
    });
    show("Supplementary groups", groups)?;
    show("no_new_privs", kernel.no_new_privs().map(|on| u8::from(on).to_string()))?;
    let sets = |pick: fn(Capabilities) -> u64, kernel: &mut dyn Kernel| {
        kernel.capabilities().map(|sets| names(pick(sets), capability_name))
    };
    if level > 1 {
        show("Effective capabilities", sets(|sets| sets.effective, kernel))?;
        show("Permitted capabilities", sets(|sets| sets.permitted, kernel))?;
    }
    show("Inheritable capabilities", sets(|sets| sets.inheritable, kernel))?;
    for (label, set) in [("Ambient capabilities", Set::Ambient), ("Capability bounding set", Set::Bounding)] {
        let bits = (0..count).try_fold(0, |bits, bit| kernel.holds(set, bit).map(|on| bits | u64::from(on) << bit));
        show(label, bits.map(|bits| names(bits, capability_name)))?;
    }
    let bits = kernel.securebits().map(|bits| {
        names(bits.into(), |bit| SECUREBITS.get(bit as usize).map_or_else(|| format!("bit_{bit}"), |name| (*name).into()))
    });
    show("Securebits", bits)?;
    let signal = kernel.death_signal().map(|number| match (number, bu_privilege::signal_name(number)) {
        (0, _) => "[none]".into(),
        (_, Some(name)) => name.into(),
        _ => number.to_string(),
    });
    show("Parent death signal", signal)?;
    Ok(status)
}

/// Run setpriv with `args`, its arguments after its name.
pub fn run(args: &[OsString], kernel: &mut dyn Kernel, out: &mut dyn Write, err: &mut dyn Write) -> u8 {
    let mut fail = |message: &str, status: u8| {
        let _ = writeln!(err, "{NAME}: {message}");
        status
    };
    // The program's own options follow it, so parsing stops at an operand.
    let parsed = match bu_opt::parse_native(TABLE, args, true, |_| false) {
        Ok(parsed) => parsed,
        Err(reason) => {
            return fail(&format!("{}\nTry '{NAME} --help' for more information.", reason.to_string_lossy()), 1)
        }
    };
    for option in &parsed.options {
        match option.name {
            "help" => return u8::from(out.write_all(HELP.as_bytes()).is_err()),
            "version" => {
                let line = bu_diag::version_line(NAME, env!("CARGO_PKG_VERSION"));
                return u8::from(writeln!(out, "{line}").is_err());
            }
            _ => {}
        }
    }
    let given = |name: &str| parsed.options.iter().filter(|option| option.name == name).count();
    let (total, dumps, lists) = (parsed.options.len() + parsed.operands.len(), given("dump"), given("list-caps"));
    let count = count(kernel);
    let unknown = |e: &io::Error| failure("cannot read the capability bounding set", e);
    if dumps > 0 {
        if total > dumps {
            return fail("--dump is incompatible with all other options", 1);
        }
        // The dump meets the same error again, and shows it.
        return dump(dumps, count.unwrap_or(CAPABILITIES.len() as u32), kernel, out, err).unwrap_or(1);
    }
    if lists > 0 {
        if total > 1 {
            return fail("--list-caps must be specified alone", 1);
        }
        let count = match count {
            Ok(count) => count,
            Err(e) => return fail(&unknown(&e), 1),
        };
        let text: String = (0..count).map(|bit| capability_name(bit) + "\n").collect();
        return u8::from(out.write_all(text.as_bytes()).is_err());
    }
    let count = match count {
        Ok(count) => count,
        // Only a change of capabilities needs the number.
        Err(e) if ["inh-caps", "ambient-caps", "bounding-set"].iter().any(|name| given(name) > 0) => {
            return fail(&unknown(&e), REFUSED);
        }
        Err(_) => 0,
    };
    let mut plan = match Plan::new(&parsed.options, count, kernel) {
        Ok(plan) => plan,
        Err(message) => return fail(&message, 1),
    };
    if parsed.operands.is_empty() {
        return fail("No program specified", 1);
    }
    if let Err(message) = plan.check(kernel) {
        return fail(&message, 1);
    }
    let environment = plan.reset.then(|| plan.environment(kernel));
    if let Err(message) = plan.apply(count, kernel) {
        return fail(&message, REFUSED);
    }
    let error = kernel.exec(&parsed.operands, environment.as_deref());
    let (message, status) = bu_privilege::not_run(parsed.operands[0], &error);
    fail(&message, status)
}

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    bu_sys::restore_sigpipe();
    let args: Vec<_> = argv.skip(1).collect();
    run(&args, &mut System, &mut bu_sys::Stdout, &mut io::stderr().lock()).into()
}

#[cfg(test)]
mod tests;
