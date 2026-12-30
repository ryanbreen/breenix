//! Allocation-free parsing and checks for the dynamic process entries in procfs.
use crate::process::namespace::Link as NsLink;

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Pid {
    Caller,
    Number(u64),
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Entry {
    Directory,
    Holds(Hold),
    Status,
    Exe,
    Stat,
    Cmdline,
    /// proc_pid_oom_score_adj(5).
    OomScoreAdj,
    /// proc_pid_oom_score(5).
    OomScore,
    /// `task`: one directory per thread of the process.
    Tasks,
    /// `task/<tid>`.
    Task(u64),
    /// `task/<tid>/kernel_output`: the thread's kernel output bytes.
    KernelOutput(u64),
    TaskFile(u64, TaskFile),
}

/// proc_pid_fd(5), proc_pid_fdinfo(5) and the corresponding proc_pid_* pages.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hold {
    Fd,
    FdInfo,
    Link(i32),
    Info(i32),
    Cwd,
    Root,
    Environ,
    /// proc_pid_auxv(5): as private as `Environ`.
    Auxv,
    /// proc_pid_mem(5): opened by `super::memory`.
    Mem,
    Comm,
    Limits,
    Statm,
    Io,
    Maps,
    Smaps,
    /// proc_pid_mountinfo(5). Anyone may read it, as /proc/mounts.
    Mountinfo,
    /// proc_pid_personality(5): private, as the page's ptrace access check
    /// makes it.
    Personality,
    /// `ns`, the directory of namespace links (namespaces(7)).
    Ns,
    /// proc_pid_mounts(5): as public as `Mountinfo`.
    Mounts,
    /// proc_pid_syscall(5): private, as the page's ptrace access check makes it.
    Syscall,
    /// proc_pid_uid_map(5) and its companions, proc_pid_projid_map(5) and
    /// proc_pid_setgroups(5): anyone may read them.
    UidMap,
    GidMap,
    ProjidMap,
    Setgroups,
    NsLink(NsLink),
}
impl Hold {
    /// The inode slot of `oom_score`, after the last `NsLink`'s.
    pub const OOM_SCORE: usize = 32;
    pub const NAMES: [&'static str; 22] = [
        "fd", "fdinfo", "cwd", "root", "environ", "comm", "limits", "statm", "io", "maps", "smaps", "mountinfo",
        "personality", "ns", "mounts", "syscall", "uid_map", "gid_map", "projid_map", "setgroups",
        "auxv", "mem",
    ];
    pub fn parse(name: &str) -> Option<Self> {
        use Hold::*;
        Some(match name {
            "fd" => Fd,
            "fdinfo" => FdInfo,
            "cwd" => Cwd,
            "root" => Root,
            "environ" => Environ,
            "auxv" => Auxv,
            "mem" => Mem,
            "comm" => Comm,
            "limits" => Limits,
            "statm" => Statm,
            "io" => Io,
            "maps" => Maps,
            "smaps" => Smaps,
            "mountinfo" => Mountinfo,
            "personality" => Personality,
            "ns" => Ns,
            "mounts" => Mounts,
            "uid_map" => UidMap,
            "gid_map" => GidMap,
            "projid_map" => ProjidMap,
            "setgroups" => Setgroups,
            // An x86-64 frame does not say whether a call or a fault made it.
            "syscall" if cfg!(any(test, target_arch = "aarch64")) => Syscall,
            _ => {
                let (dir, n) = name.split_once('/')?;
                if dir == "ns" {
                    return self::NsLink::parse(n).map(Hold::NsLink);
                }
                let fd = i32::try_from(number(n)?).ok()?;
                match dir {
                    "fd" => Link(fd),
                    "fdinfo" => Info(fd),
                    _ => return None,
                }
            }
        })
    }
    /// Whether the open and the look at it ask who may. `super::memory` asks for `mem`.
    pub fn private(self) -> bool {
        !matches!(self, Self::Mem | Self::Comm | Self::Limits | Self::Statm | Self::Mountinfo | Self::Mounts) && !self.of_user_ns()
    }
    /// Whether it is of the process's user namespace, and can be written.
    pub fn of_user_ns(self) -> bool {
        matches!(self, Self::UidMap | Self::GidMap | Self::ProjidMap | Self::Setgroups)
    }
    pub fn link(self) -> bool {
        matches!(self, Self::Cwd | Self::Root | Self::Link(_) | Self::NsLink(_))
    }
    pub fn slot(self) -> usize {
        use Hold::*;
        match self {
            Fd => 0,
            FdInfo => 1,
            Cwd => 2,
            Root => 3,
            Environ => 4,
            Comm => 5,
            Limits => 6,
            Statm => 7,
            Io => 8,
            Maps => 9,
            Smaps => 10,
            Mountinfo => 11,
            Personality => 12,
            Ns => 13,
            Mounts => 14,
            Syscall => 15,
            UidMap => 16,
            GidMap => 17,
            ProjidMap => 18,
            Setgroups => 19,
            Auxv => 20,
            Mem => 21,
            NsLink(link) => 22 + link.slot(),
            Link(n) => Self::OOM_SCORE + 1 + 2 * n as usize,
            Info(n) => Self::OOM_SCORE + 2 + 2 * n as usize,
        }
    }
}

#[cfg(test)]
#[test]
fn descriptor_and_process_visibility() {
    assert_eq!(parse("/proc/1/statm"), Some((Pid::Number(1), Entry::Holds(Hold::Statm))));
    for (i, name) in Hold::NAMES.into_iter().enumerate() {
        let h = Hold::parse(name).unwrap();
        assert_eq!(h.slot(), i);
        assert_eq!(h.private(), !matches!(name, "mem" | "comm" | "limits" | "statm" | "mountinfo" | "mounts"
            | "uid_map" | "gid_map" | "projid_map" | "setgroups"));
        assert_eq!(h.link(), matches!(name, "cwd" | "root"));
    }
    assert_eq!(Hold::parse("fd/0"), Some(Hold::Link(0)));
    assert_eq!(Hold::parse("fdinfo/42"), Some(Hold::Info(42)));
    // namespaces(7): the links are as private as fd's, and share no inode slot.
    let mut slots: Vec<usize> = (0..Hold::NAMES.len()).collect();
    for name in NsLink::NAMES {
        let h = Hold::parse(&format!("ns/{name}")).unwrap();
        assert!(h.private() && h.link(), "{name}");
        slots.push(h.slot());
    }
    slots.push(Hold::OOM_SCORE);
    slots.extend([Hold::Link(0), Hold::Info(0), Hold::Link(1), Hold::Info(1)].map(Hold::slot));
    assert!(slots.windows(2).all(|pair| pair[0] < pair[1]), "{slots:?}");
    for path in ["fd/-1", "fd/01", "fd/2147483648", "fdinfo/1/x", "ns/", "ns/user/x", "ns/zzz"] {
        assert_eq!(Hold::parse(path), None);
    }
}

/// proc_pid_task(5). The directory and kernel_output use slots 0 and 1.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TaskFile {
    Stat = 2,
    Status,
    Comm,
    Cmdline,
    /// proc_pid_task_children: the children, by their numbers.
    Children,
    /// The process's memory, as `Hold::Mem`.
    Mem,
}
impl TaskFile {
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "stat" => Some(Self::Stat),
            "status" => Some(Self::Status),
            "comm" => Some(Self::Comm),
            "cmdline" => Some(Self::Cmdline),
            "children" => Some(Self::Children),
            "mem" => Some(Self::Mem),
            _ => None,
        }
    }
}

/// A decimal id: unsigned, without a leading 0, and within u64.
pub(crate) fn number(text: &str) -> Option<u64> {
    if text.is_empty()
        || !text.bytes().all(|b| b.is_ascii_digit())
        || (text.len() > 1 && text.starts_with('0'))
    {
        return None;
    }
    text.parse().ok()
}

pub(super) fn parse(path: &str) -> Option<(Pid, Entry)> {
    parse_relative(path.strip_prefix("/proc/")?)
}

pub(super) fn parse_relative(relative: &str) -> Option<(Pid, Entry)> {
    let relative = relative.trim_end_matches('/');
    let (pid, tail) = relative.split_once('/').unwrap_or((relative, ""));
    let pid = if pid == "self" {
        Pid::Caller
    } else {
        if pid.is_empty()
            || !pid.bytes().all(|b| b.is_ascii_digit())
            || (pid.len() > 1 && pid.starts_with('0'))
        {
            return None;
        }
        Pid::Number(pid.parse().ok()?)
    };
    let entry = match tail {
        "" => Entry::Directory,
        "status" => Entry::Status,
        "exe" => Entry::Exe,
        "stat" => Entry::Stat,
        "cmdline" => Entry::Cmdline,
        "oom_score_adj" => Entry::OomScoreAdj,
        "oom_score" => Entry::OomScore,
        "task" => Entry::Tasks,
        _ => {
            if let Some(h) = Hold::parse(tail) {
                return Some((pid, Entry::Holds(h)));
            }
            let rest = tail.strip_prefix("task/")?;
            match rest.split_once('/') {
                None => Entry::Task(number(rest)?),
                Some((tid, "kernel_output")) => Entry::KernelOutput(number(tid)?),
                Some((tid, name)) => Entry::TaskFile(number(tid)?, TaskFile::parse(name)?),
            }
        }
    };
    Some((pid, entry))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numeric_and_caller_paths() {
        assert_eq!(parse("/proc/self/exe"), Some((Pid::Caller, Entry::Exe)));
        assert_eq!(parse("/proc/self/status"), Some((Pid::Caller, Entry::Status)));
        assert_eq!(parse("/proc/self"), Some((Pid::Caller, Entry::Directory)));
        assert_eq!(parse("/proc/123/exe"), Some((Pid::Number(123), Entry::Exe)));
        assert_eq!(parse("/proc/123/stat"), Some((Pid::Number(123), Entry::Stat)));
        assert_eq!(parse("/proc/self/cmdline"), Some((Pid::Caller, Entry::Cmdline)));
        assert_eq!(parse("/proc/123/"), Some((Pid::Number(123), Entry::Directory)));
        assert_eq!(
            parse("/proc/18446744073709551615/status"),
            Some((Pid::Number(u64::MAX), Entry::Status))
        );
        assert_eq!(parse("/proc/12/task"), Some((Pid::Number(12), Entry::Tasks)));
        assert_eq!(
            parse("/proc/12/task/40"),
            Some((Pid::Number(12), Entry::Task(40)))
        );
        assert_eq!(
            parse("/proc/self/task/40/kernel_output"),
            Some((Pid::Caller, Entry::KernelOutput(40)))
        );
        for bad in [
            "/proc/12/task/040",
            "/proc/12/task/x",
            "/proc/12/task/40/other",
            "/proc/12/task/40/kernel_output/x",
        ] {
            assert_eq!(parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn reject_malformed_process_paths() {
        for path in [
            "/proc/",
            "/proc//exe",
            "/proc/+1/exe",
            "/proc/-1/exe",
            "/proc/01/exe",
            "/proc/1x/exe",
            "/proc/18446744073709551616/exe",
            "/proc/1/exe/child",
            "/proc/1/unknown",
            "/proc/selfish/exe",
            "/proc/self//exe",
            "proc/1/exe",
            "/process/1/exe",
            "/proc/1/stat/x",
            "/proc/1/statm/x",
        ] {
            assert_eq!(parse(path), None, "{path}");
        }
    }
}
