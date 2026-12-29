//! The kinds of namespace and the links that name them in `/proc/<pid>/ns`
//! (namespaces(7)). A process can have a user, PID, mount, UTS, or IPC namespace
//! of its own (`process::namespaces`); of each other kind there is the initial
//! one, which every process is in.

/// One kind of namespace, and the initial namespace of that kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Cgroup,
    Ipc,
    Mnt,
    Net,
    Pid,
    Time,
    User,
    Uts,
}

impl Kind {
    pub const ALL: [Kind; 8] =
        [Kind::Cgroup, Kind::Ipc, Kind::Mnt, Kind::Net, Kind::Pid, Kind::Time, Kind::User, Kind::Uts];

    /// The kind's place in `ALL`.
    pub const fn slot(self) -> usize {
        self as usize
    }

    /// The type a link's text gives before its inode number.
    pub fn name(self) -> &'static str {
        match self {
            Kind::Cgroup => "cgroup",
            Kind::Ipc => "ipc",
            Kind::Mnt => "mnt",
            Kind::Net => "net",
            Kind::Pid => "pid",
            Kind::Time => "time",
            Kind::User => "user",
            Kind::Uts => "uts",
        }
    }

    /// The CLONE_NEW* flag that names the kind to setns(2) and that
    /// NS_GET_NSTYPE returns (rust-lang libc crate, Linux).
    pub const fn flag(self) -> u32 {
        match self {
            Kind::Cgroup => 0x0200_0000,
            Kind::Ipc => 0x0800_0000,
            Kind::Mnt => 0x0002_0000, // CLONE_NEWNS
            Kind::Net => 0x4000_0000,
            Kind::Pid => 0x2000_0000,
            Kind::Time => 0x0000_0080,
            Kind::User => 0x1000_0000,
            Kind::Uts => 0x0400_0000,
        }
    }

    /// The initial namespace's inode number, as the listing in namespaces(7)
    /// shows it.
    pub fn inode(self) -> u64 {
        match self {
            Kind::Time => 4026531834,
            Kind::Cgroup => 4026531835,
            Kind::Pid => 4026531836,
            Kind::User => 4026531837,
            Kind::Uts => 4026531838,
            Kind::Ipc => 4026531839,
            Kind::Mnt => 4026531840,
            Kind::Net => 4026531969,
        }
    }
}

/// A link in `/proc/<pid>/ns`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Link {
    Cgroup,
    Ipc,
    Mnt,
    Net,
    Pid,
    PidForChildren,
    Time,
    TimeForChildren,
    User,
    Uts,
}

impl Link {
    const ALL: [Link; 10] = [
        Link::Cgroup, Link::Ipc, Link::Mnt, Link::Net, Link::Pid, Link::PidForChildren, Link::Time,
        Link::TimeForChildren, Link::User, Link::Uts,
    ];
    /// The names, in listing order.
    pub const NAMES: [&'static str; 10] = [
        "cgroup", "ipc", "mnt", "net", "pid", "pid_for_children", "time", "time_for_children", "user", "uts",
    ];

    pub fn parse(name: &str) -> Option<Self> {
        Self::NAMES.iter().position(|known| *known == name).map(|slot| Self::ALL[slot])
    }

    /// The link's place in `NAMES`.
    pub fn slot(self) -> usize {
        self as usize
    }

    /// The link of a process's own namespace of `kind`.
    pub fn of(kind: Kind) -> Self {
        match kind {
            Kind::Cgroup => Link::Cgroup,
            Kind::Ipc => Link::Ipc,
            Kind::Mnt => Link::Mnt,
            Kind::Net => Link::Net,
            Kind::Pid => Link::Pid,
            Kind::Time => Link::Time,
            Kind::User => Link::User,
            Kind::Uts => Link::Uts,
        }
    }

    /// The kind of what the link names.
    pub fn kind(self) -> Kind {
        match self {
            Link::Cgroup => Kind::Cgroup,
            Link::Ipc => Kind::Ipc,
            Link::Mnt => Kind::Mnt,
            Link::Net => Kind::Net,
            Link::Pid | Link::PidForChildren => Kind::Pid,
            Link::Time | Link::TimeForChildren => Kind::Time,
            Link::User => Kind::User,
            Link::Uts => Kind::Uts,
        }
    }
}
