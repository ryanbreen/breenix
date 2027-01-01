//! What a unit file says, by systemd.unit(5), systemd.service(5), systemd.exec(5), systemd.kill(5), systemd.timer(5),
//! and systemd.socket(5).
//!
//! A setting is known and holds, is known and does not hold here (`not_in_force`), or is unknown. None of the last
//! two keeps a unit from working, and the log names each of them.
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

use bu_unit::Name;

use crate::{
    calendar::Calendar,
    command::{self, Command},
    names::{self, Facts},
    span::{self, INFINITY, MS, SECOND},
};

/// How a unit hangs on others.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Dep {
    Requires,
    Requisite,
    Wants,
    BindsTo,
    PartOf,
    Upholds,
    Conflicts,
    Before,
    After,
    OnFailure,
    OnSuccess,
    ReloadsTo,
    StopsTo,
    Triggers,
    // The other ends of these.
    RequiredBy,
    RequisiteOf,
    WantedBy,
    BoundBy,
    ConsistsOf,
    UpheldBy,
    ConflictedBy,
    OnFailureOf,
    OnSuccessOf,
    ReloadsFrom,
    StopsFrom,
    TriggeredBy,
}

/// Each with its name in `systemctl show`, and its other end.
pub const DEPS: [(Dep, &str, Dep); 26] = [
    (Dep::Requires, "Requires", Dep::RequiredBy),
    (Dep::Requisite, "Requisite", Dep::RequisiteOf),
    (Dep::Wants, "Wants", Dep::WantedBy),
    (Dep::BindsTo, "BindsTo", Dep::BoundBy),
    (Dep::PartOf, "PartOf", Dep::ConsistsOf),
    (Dep::Upholds, "Upholds", Dep::UpheldBy),
    (Dep::Conflicts, "Conflicts", Dep::ConflictedBy),
    (Dep::Before, "Before", Dep::After),
    (Dep::After, "After", Dep::Before),
    (Dep::OnFailure, "OnFailure", Dep::OnFailureOf),
    (Dep::OnSuccess, "OnSuccess", Dep::OnSuccessOf),
    (Dep::ReloadsTo, "PropagatesReloadTo", Dep::ReloadsFrom),
    (Dep::StopsTo, "PropagatesStopTo", Dep::StopsFrom),
    (Dep::Triggers, "Triggers", Dep::TriggeredBy),
    (Dep::RequiredBy, "RequiredBy", Dep::Requires),
    (Dep::RequisiteOf, "RequisiteOf", Dep::Requisite),
    (Dep::WantedBy, "WantedBy", Dep::Wants),
    (Dep::BoundBy, "BoundBy", Dep::BindsTo),
    (Dep::ConsistsOf, "ConsistsOf", Dep::PartOf),
    (Dep::UpheldBy, "UpheldBy", Dep::Upholds),
    (Dep::ConflictedBy, "ConflictedBy", Dep::Conflicts),
    (Dep::OnFailureOf, "OnFailureOf", Dep::OnFailure),
    (Dep::OnSuccessOf, "OnSuccessOf", Dep::OnSuccess),
    (Dep::ReloadsFrom, "ReloadPropagatedFrom", Dep::ReloadsTo),
    (Dep::StopsFrom, "StopPropagatedFrom", Dep::StopsTo),
    (Dep::TriggeredBy, "TriggeredBy", Dep::Triggers),
];

impl Dep {
    pub fn inverse(self) -> Dep {
        DEPS[self as usize].2
    }
}

pub type Deps = BTreeMap<Dep, BTreeSet<String>>;

/// `ConditionPathExists=|!/x` and the others.
#[derive(Clone, Debug, PartialEq)]
pub struct Condition {
    /// The name of the setting without `Condition` or `Assert`.
    pub kind: String,
    pub value: String,
    /// One of those that trigger is enough.
    pub triggers: bool,
    pub negated: bool,
}

const CONDITIONS: [&str; 34] = [
    "PathExists", "PathExistsGlob", "PathIsDirectory", "PathIsSymbolicLink", "PathIsMountPoint", "PathIsReadWrite", "PathIsEncrypted",
    "DirectoryNotEmpty", "FileNotEmpty", "FileIsExecutable", "User", "Group", "Host", "KernelCommandLine", "KernelVersion", "Version",
    "Architecture", "Virtualization", "ACPower", "FirstBoot", "NeedsUpdate", "Environment", "Capability", "Memory", "CPUs", "OSRelease",
    "Security", "ControlGroupController", "CPUFeature", "Credential", "Firmware", "MemoryPressure", "CPUPressure", "IOPressure",
];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ServiceType {
    #[default]
    Simple,
    Exec,
    Forking,
    Oneshot,
    Notify,
    Idle,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Restart {
    #[default]
    No,
    Always,
    OnSuccess,
    OnFailure,
    OnAbnormal,
    OnAbort,
    OnWatchdog,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Notify {
    #[default]
    None,
    Main,
    Exec,
    All,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum KillMode {
    #[default]
    ControlGroup,
    Mixed,
    Process,
    None,
}

/// Where a standard descriptor of a program leads.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Stream {
    #[default]
    Null,
    /// The log of the unit; `true` for the console too.
    Log(bool),
    /// As the descriptor before it.
    Inherit,
    Tty,
    Socket,
    /// A descriptor that a socket unit passes, by its name.
    Named(String),
    File(String),
    Append(String),
    Truncate(String),
    /// Bytes to read.
    Data(Vec<u8>),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum System {
    #[default]
    No,
    /// `/usr` and the boot folders.
    Yes,
    /// `/etc` too.
    Full,
    /// Everything but `/dev`, `/proc`, and `/sys`.
    Strict,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Home {
    #[default]
    No,
    Yes,
    ReadOnly,
    Tmpfs,
}

/// The five folders that a service can have made for it.
pub const FOLDERS: [(&str, &str, &str); 5] = [
    ("RuntimeDirectory", "/run", "RUNTIME_DIRECTORY"),
    ("StateDirectory", "/var/lib", "STATE_DIRECTORY"),
    ("CacheDirectory", "/var/cache", "CACHE_DIRECTORY"),
    ("LogsDirectory", "/var/log", "LOGS_DIRECTORY"),
    ("ConfigurationDirectory", "/etc", "CONFIGURATION_DIRECTORY"),
];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Preserve {
    #[default]
    No,
    Yes,
    Restart,
}

/// What the kernel has to keep a service from.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Protection {
    pub no_new_privileges: bool,
    /// The capabilities that stay, as bits.
    pub bounding: Option<u64>,
    pub ambient: u64,
    pub private_tmp: bool,
    pub system: System,
    pub home: Home,
    /// Folders and files, each with whether it may be missing.
    pub read_only: Vec<(String, bool)>,
    pub read_write: Vec<(String, bool)>,
    pub inaccessible: Vec<(String, bool)>,
    /// From, to, whether it may be missing, and whether nothing there can be written.
    pub binds: Vec<(String, String, bool, bool)>,
    /// Folders that begin empty, with whether nothing there can be written.
    pub empty: Vec<(String, bool)>,
    pub private_ipc: bool,
    pub hostname: bool,
    /// Families of sockets, and whether these are the ones that are allowed.
    pub families: Option<(bool, BTreeSet<u32>)>,
    pub calls: Option<(bool, BTreeSet<String>)>,
    /// A list of what is allowed has something that is not known here, so that it would refuse too much.
    pub calls_lost: bool,
    /// What a refused call says, or none for the end of the process.
    pub call_error: Option<i32>,
    pub native_calls: bool,
    /// The bits of clone(2) for namespaces that are refused.
    pub namespaces: u64,
    pub realtime: bool,
    pub personality: bool,
    pub write_execute: bool,
    pub set_user_id: bool,
    pub clock: bool,
    pub modules: bool,
    /// What can be set of the kernel in /proc and /sys.
    pub tunables: bool,
    pub kernel_log: bool,
    pub control_groups: bool,
}

/// How a program is started.
#[derive(Clone, Debug, PartialEq)]
pub struct Exec {
    pub user: Option<String>,
    pub group: Option<String>,
    pub supplementary: Vec<String>,
    /// The folder, and whether it may be missing. `~` is the home folder.
    pub working: Option<(String, bool)>,
    pub root: Option<String>,
    pub environment: Vec<(String, String)>,
    /// The files, and whether each may be missing.
    pub environment_files: Vec<(String, bool)>,
    pub pass: Vec<String>,
    pub unset: Vec<String>,
    pub umask: u32,
    /// The number of a limit, and its soft and its hard value.
    pub limits: BTreeMap<u32, (u64, u64)>,
    pub nice: Option<i32>,
    pub policy: Option<i32>,
    pub priority: Option<i32>,
    pub processors: Vec<usize>,
    pub oom: Option<i32>,
    pub input: Stream,
    pub output: Option<Stream>,
    pub error: Option<Stream>,
    pub tty: Option<String>,
    pub identifier: Option<String>,
    pub folders: [Vec<String>; 5],
    pub folder_modes: [u32; 5],
    pub preserve: Preserve,
    pub keep_sigpipe: bool,
    pub protection: Protection,
}

impl Default for Exec {
    fn default() -> Self {
        Self {
            user: None, group: None, supplementary: Vec::new(), working: None, root: None, environment: Vec::new(),
            environment_files: Vec::new(), pass: Vec::new(), unset: Vec::new(), umask: 0o022, limits: BTreeMap::new(), nice: None,
            policy: None, priority: None, processors: Vec::new(), oom: None, input: Stream::Null, output: None, error: None, tty: None,
            identifier: None, folders: Default::default(), folder_modes: [0o755; 5], preserve: Preserve::No, keep_sigpipe: false,
            protection: Protection::default(),
        }
    }
}

/// The commands of a service, in the order in which they come.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Step {
    Condition,
    StartPre,
    Start,
    StartPost,
    Reload,
    Stop,
    StopPost,
}

pub const STEPS: [(Step, &str); 7] = [
    (Step::Condition, "ExecCondition"), (Step::StartPre, "ExecStartPre"), (Step::Start, "ExecStart"),
    (Step::StartPost, "ExecStartPost"), (Step::Reload, "ExecReload"), (Step::Stop, "ExecStop"), (Step::StopPost, "ExecStopPost"),
];

/// Exit statuses and signals.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Statuses {
    pub codes: BTreeSet<i32>,
    pub signals: BTreeSet<i32>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Service {
    pub kind: Option<ServiceType>,
    pub commands: BTreeMap<Step, Vec<Command>>,
    pub remain: bool,
    pub guess_main: bool,
    pub pid_file: Option<String>,
    pub restart: Restart,
    pub restart_delay: u64,
    /// None is the usual limit, which a oneshot service does not have.
    pub start_timeout: Option<u64>,
    pub stop_timeout: u64,
    pub run_limit: u64,
    pub watchdog: u64,
    pub notify: Option<Notify>,
    pub success: Statuses,
    pub prevent: Statuses,
    pub force: Statuses,
    pub sockets: Vec<String>,
    pub exec: Exec,
    pub kill_mode: KillMode,
    pub kill_signal: i32,
    pub restart_signal: Option<i32>,
    pub final_signal: i32,
    pub watchdog_signal: i32,
    pub hang_up: bool,
    pub kill: bool,
}

/// How long a start and a stop may take when a unit does not say it.
pub const TIMEOUT: u64 = 90 * SECOND;

impl Default for Service {
    fn default() -> Self {
        Self {
            kind: None, commands: BTreeMap::new(), remain: false, guess_main: true, pid_file: None, restart: Restart::No,
            restart_delay: 100 * MS, start_timeout: None, stop_timeout: TIMEOUT, run_limit: INFINITY, watchdog: 0, notify: None,
            success: Statuses::default(), prevent: Statuses::default(), force: Statuses::default(), sockets: Vec::new(),
            exec: Exec::default(), kill_mode: KillMode::ControlGroup, kill_signal: 15, restart_signal: None, final_signal: 9,
            watchdog_signal: 6, hang_up: false, kill: true,
        }
    }
}

impl Service {
    pub fn commands(&self, step: Step) -> &[Command] {
        self.commands.get(&step).map_or(&[], Vec::as_slice)
    }
    /// The type that the file says, or that its commands mean.
    pub fn is(&self) -> ServiceType {
        self.kind.unwrap_or(if self.commands(Step::Start).is_empty() { ServiceType::Oneshot } else { ServiceType::Simple })
    }
    /// Which processes may tell of the service.
    pub fn notify(&self) -> Notify {
        match self.notify {
            None | Some(Notify::None) if self.is() == ServiceType::Notify || self.watchdog > 0 => Notify::Main,
            access => access.unwrap_or_default(),
        }
    }
    pub fn start_timeout(&self) -> u64 {
        self.start_timeout.unwrap_or(if self.is() == ServiceType::Oneshot { INFINITY } else { TIMEOUT })
    }
}

/// When a timer elapses: after an event, or by the calendar.
#[derive(Clone, Debug)]
pub enum Trigger {
    /// The setting without `Sec`, and the span.
    After(&'static str, u64),
    Calendar(Box<Calendar>),
}

const AFTER: [&str; 5] = ["OnActive", "OnBoot", "OnStartup", "OnUnitActive", "OnUnitInactive"];

#[derive(Clone, Debug)]
pub struct Timer {
    pub triggers: Vec<Trigger>,
    pub accuracy: u64,
    pub delay: u64,
    pub fixed_delay: bool,
    pub persistent: bool,
    pub remain: bool,
    pub unit: Option<String>,
}

impl Default for Timer {
    fn default() -> Self {
        Self { triggers: Vec::new(), accuracy: span::MINUTE, delay: 0, fixed_delay: false, persistent: false, remain: true, unit: None }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Listen {
    Stream,
    Datagram,
    Packet,
    Fifo,
}

impl Listen {
    pub fn name(self) -> &'static str {
        match self { Listen::Stream => "Stream", Listen::Datagram => "Datagram", Listen::Packet => "SequentialPacket", Listen::Fifo => "FIFO" }
    }
}

/// An address to listen on.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Address {
    Path(String),
    /// A name that no file has.
    Abstract(String),
    /// None is every address, with IPv6 and IPv4.
    Net(Option<std::net::IpAddr>, u16),
}

impl std::fmt::Display for Address {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Address::Path(path) => f.write_str(path),
            Address::Abstract(name) => write!(f, "@{name}"),
            Address::Net(None, port) => write!(f, "[::]:{port}"),
            Address::Net(Some(ip), port) => write!(f, "{}", std::net::SocketAddr::new(*ip, *port)),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Socket {
    pub listen: Vec<(Listen, Address)>,
    pub accept: bool,
    pub service: Option<String>,
    pub user: Option<String>,
    pub group: Option<String>,
    pub mode: u32,
    pub folder_mode: u32,
    pub backlog: u32,
    pub connections: usize,
    /// So many starts in this time are the limit. None is what is usual.
    pub limit_interval: u64,
    pub limit_burst: Option<u32>,
    pub remove: bool,
    pub name: Option<String>,
    pub links: Vec<String>,
    /// `both`, `ipv6-only`, or as the system has it.
    pub ipv6_only: Option<bool>,
    pub reuse_port: bool,
    pub keep_alive: bool,
    pub no_delay: bool,
    pub credentials: bool,
}

impl Default for Socket {
    fn default() -> Self {
        Self {
            listen: Vec::new(), accept: false, service: None, user: None, group: None, mode: 0o666, folder_mode: 0o755, backlog: 4096,
            connections: 64, limit_interval: 2 * SECOND, limit_burst: None, remove: false, name: None, links: Vec::new(), ipv6_only: None,
            reuse_port: false, keep_alive: false, no_delay: false, credentials: false,
        }
    }
}

#[derive(Clone, Debug)]
pub enum Body {
    Target,
    Service(Box<Service>),
    Timer(Timer),
    Socket(Socket),
    /// A service of init's own table.
    Table(String),
    /// Of a type that init has no part in: it is there or not.
    Other,
}

/// Whether the files of a unit can be used.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Load {
    Loaded,
    Missing,
    Masked,
    /// A setting is wrong in a way that keeps the unit from starting, and why.
    Bad(String),
    /// The files cannot be read, and why.
    Error(String),
}

impl Load {
    pub fn name(&self) -> &'static str {
        match self {
            Load::Loaded => "loaded",
            Load::Missing => "not-found",
            Load::Masked => "masked",
            Load::Bad(_) => "bad-setting",
            Load::Error(_) => "error",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Definition {
    pub name: Name,
    /// The other names that led to it.
    pub names: BTreeSet<String>,
    pub load: Load,
    pub file: Option<PathBuf>,
    pub dropins: Vec<PathBuf>,
    /// Which files these were: when each was changed, and how long it is.
    pub stamps: Vec<(PathBuf, u64, u64)>,
    /// Everybody can read all of these files.
    pub open: bool,
    pub description: String,
    pub documentation: Vec<String>,
    pub deps: Deps,
    pub default_deps: bool,
    pub refuse_start: bool,
    pub refuse_stop: bool,
    pub allow_isolate: bool,
    pub ignore_on_isolate: bool,
    pub unneeded: bool,
    pub limit_interval: u64,
    pub limit_burst: u32,
    pub job_timeout: u64,
    pub conditions: Vec<Condition>,
    pub asserts: Vec<Condition>,
    /// The settings that are written there and do not hold.
    pub not_in_force: Vec<String>,
    pub body: Body,
}

/// What became of one setting.
enum Set {
    Done,
    NotInForce,
    Unknown,
    /// It counts for nothing, and why.
    Ignored(String),
    /// The unit cannot start, and why.
    Bad(String),
}

pub fn truth(text: &str) -> Option<bool> {
    match text.to_ascii_lowercase().as_str() {
        "1" | "yes" | "y" | "true" | "t" | "on" => Some(true),
        "0" | "no" | "n" | "false" | "f" | "off" => Some(false),
        _ => None,
    }
}

fn mode(text: &str) -> Option<u32> {
    u32::from_str_radix(text, 8).ok().filter(|&mode| mode <= 0o7777)
}

/// The name of an account or its number. Names of other systems can have more, but none that breaks a line of a table.
fn is_account(name: &str) -> bool {
    !name.is_empty() && name.len() <= 256 && !name.contains([':', '/', '\n', '\0', ' ', '\t']) && !name.starts_with('-')
}

const LIMITS: [(&str, u32); 16] = [
    ("CPU", 0), ("FSIZE", 1), ("DATA", 2), ("STACK", 3), ("CORE", 4), ("RSS", 5), ("NPROC", 6), ("NOFILE", 7), ("MEMLOCK", 8), ("AS", 9),
    ("LOCKS", 10), ("SIGPENDING", 11), ("MSGQUEUE", 12), ("NICE", 13), ("RTPRIO", 14), ("RTTIME", 15),
];

pub fn limit_names() -> impl Iterator<Item = (&'static str, u32)> {
    LIMITS.into_iter()
}

/// A value of a limit: a number, with a suffix for bytes, or a span for the two of time.
fn limit(kind: u32, text: &str) -> Option<u64> {
    if text == "infinity" { return Some(INFINITY); }
    match kind {
        0 => span::parse(text).map(|span| span.div_ceil(SECOND)),
        15 => span::parse_in(text, 1),
        1..=5 | 8 | 9 | 12 => bytes(text),
        _ => text.parse().ok(),
    }
}

fn bytes(text: &str) -> Option<u64> {
    let digits = text.trim_end_matches(|c: char| c.is_ascii_alphabetic());
    let shift = match &text[digits.len()..] { "" | "B" => 0, "K" => 10, "M" => 20, "G" => 30, "T" => 40, "P" => 50, "E" => 60, _ => return None };
    digits.trim().parse::<u64>().ok()?.checked_mul(1 << shift)
}

/// Capabilities by their numbers.
pub const CAPABILITIES: [&str; 41] = [
    "chown", "dac_override", "dac_read_search", "fowner", "fsetid", "kill", "setgid", "setuid", "setpcap", "linux_immutable",
    "net_bind_service", "net_broadcast", "net_admin", "net_raw", "ipc_lock", "ipc_owner", "sys_module", "sys_rawio", "sys_chroot",
    "sys_ptrace", "sys_pacct", "sys_admin", "sys_boot", "sys_nice", "sys_resource", "sys_time", "sys_tty_config", "mknod", "lease",
    "audit_write", "audit_control", "setfcap", "mac_override", "mac_admin", "syslog", "wake_alarm", "block_suspend", "audit_read",
    "perfmon", "bpf", "checkpoint_restore",
];
const ALL_CAPABILITIES: u64 = (1 << CAPABILITIES.len()) - 1;

fn capabilities(text: &str) -> (u64, Vec<String>) {
    let (mut set, mut unknown) = (0, Vec::new());
    for word in text.split_ascii_whitespace() {
        let name = word.to_ascii_lowercase();
        match CAPABILITIES.iter().position(|known| name.strip_prefix("cap_") == Some(known)) {
            Some(bit) => set |= 1 << bit,
            None => unknown.push(word.to_string()),
        }
    }
    (set, unknown)
}

const FAMILIES: [(&str, u32); 9] = [
    ("AF_UNIX", 1), ("AF_LOCAL", 1), ("AF_INET", 2), ("AF_INET6", 10), ("AF_NETLINK", 16), ("AF_PACKET", 17), ("AF_ALG", 38),
    ("AF_BLUETOOTH", 31), ("AF_VSOCK", 40),
];
/// The names of the families in `set`.
pub fn families(set: &BTreeSet<u32>) -> String {
    let names = set.iter().filter_map(|family| FAMILIES.iter().find(|(_, known)| known == family));
    names.map(|(name, _)| *name).collect::<Vec<_>>().join(" ")
}

const NAMESPACES: [(&str, u64); 8] = [
    ("cgroup", 0x0200_0000), ("ipc", 0x0800_0000), ("net", 0x4000_0000), ("mnt", 0x0002_0000), ("pid", 0x2000_0000),
    ("user", 0x1000_0000), ("uts", 0x0400_0000), ("time", 0x80),
];

/// Settings that systemd has and that say nothing here. Some protect, some limit, and some only describe; none of them holds.
const ELSEWHERE: &str = " \
JoinsNamespaceOf RequiresMountsFor WantsMountsFor OnSuccessJobMode OnFailureJobMode JobRunningTimeoutSec JobTimeoutAction \
JobTimeoutRebootArgument StartLimitAction FailureAction SuccessAction FailureActionExitStatus SuccessActionExitStatus RebootArgument \
SourcePath CollectMode SurviveFinalKillSignal \
BusName ExitType RestartMode RestartSteps RestartMaxDelaySec TimeoutAbortSec TimeoutStartFailureMode TimeoutStopFailureMode \
RuntimeRandomizedExtraSec RootDirectoryStartOnly NonBlocking FileDescriptorStoreMax FileDescriptorStorePreserve USBFunctionDescriptors \
USBFunctionStrings OOMPolicy OpenFile ReloadSignal RefreshOnReload \
RootImage RootImageOptions RootImagePolicy MountImagePolicy ExtensionImagePolicy RootEphemeral RootHash RootHashSignature RootVerity \
MountAPIVFS BindLogSockets MountImages ExtensionImages ExtensionDirectories SetLoginEnvironment PAMName SecureBits AppArmorProfile \
SELinuxContext SmackProcessLabel KeyringMode TimerSlackNSec Personality CoredumpFilter LimitsPolicy CPUSchedulingResetOnFork NUMAPolicy \
NUMAMask IOSchedulingClass IOSchedulingPriority ExecPaths NoExecPaths ExecSearchPath PrivateTmpEx PrivateDevices PrivateNetwork \
NetworkNamespacePath IPCNamespacePath MemoryKSM PrivatePIDs PrivateUsers \
PrivateMounts MountFlags ProtectProc ProcSubset RemoveIPC SystemCallLog SyslogFacility SyslogLevel SyslogLevelPrefix LogLevelMax \
LogExtraFields LogRateLimitIntervalSec LogRateLimitBurst LogFilterPatterns LogNamespace TTYReset TTYVHangup TTYVTDisallocate TTYRows \
TTYColumns ImportCredential LoadCredential LoadCredentialEncrypted SetCredential SetCredentialEncrypted UtmpIdentifier UtmpMode \
TimeoutCleanSec \
CPUAccounting CPUWeight StartupCPUWeight CPUQuota CPUQuotaPeriodSec CPUShares StartupCPUShares AllowedCPUs StartupAllowedCPUs \
AllowedMemoryNodes StartupAllowedMemoryNodes MemoryAccounting MemoryMin MemoryLow MemoryHigh MemoryMax MemorySwapMax MemoryZSwapMax \
MemoryZSwapWriteback MemoryLimit StartupMemoryLow StartupMemoryHigh StartupMemoryMax StartupMemorySwapMax StartupMemoryZSwapMax \
DefaultMemoryMin DefaultMemoryLow DefaultStartupMemoryLow TasksAccounting TasksMax IOAccounting IOWeight StartupIOWeight IODeviceWeight \
IOReadBandwidthMax IOWriteBandwidthMax IOReadIOPSMax IOWriteIOPSMax IODeviceLatencyTargetSec BlockIOAccounting BlockIOWeight \
IPAccounting IPAddressAllow IPAddressDeny SocketBindAllow SocketBindDeny RestrictNetworkInterfaces NFTSet IPIngressFilterPath \
IPEgressFilterPath BPFProgram DeviceAllow DevicePolicy Slice Delegate DelegateSubgroup DisableControllers ManagedOOMSwap \
ManagedOOMMemoryPressure ManagedOOMMemoryPressureLimit ManagedOOMMemoryPressureDurationSec ManagedOOMPreference MemoryPressureWatch \
MemoryPressureThresholdSec CoredumpReceive \
OnClockChange OnTimezoneChange WakeSystem DeferReactivation \
ListenNetlink ListenSpecial ListenMessageQueue ListenUSBFunction SocketProtocol BindToDevice KeepAliveTimeSec KeepAliveIntervalSec \
KeepAliveProbes DeferAcceptSec Priority ReceiveBuffer SendBuffer IPTOS IPTTL Mark SmackLabel SmackLabelIPIn SmackLabelIPOut \
SELinuxContextFromNet PipeSize MessageQueueMaxMessages MessageQueueMessageSize FreeBind Transparent Broadcast PassSecurity \
PassPacketInfo PassFileDescriptorsToExec Timestamping TCPCongestion ExecStopPre MaxConnectionsPerSource Writable FlushPending \
PollLimitIntervalSec PollLimitBurst ";

/// Whether the value of such a setting asks for nothing, so that nothing is missing.
fn asks_nothing(value: &str) -> bool {
    ["", "no", "false", "0", "off", "infinity", "default", "none", "auto"].contains(&value)
}

/// Words of a setting that is one list over all its lines. An empty value begins it anew.
fn extend(list: &mut Vec<String>, value: &str) {
    if value.is_empty() { return list.clear(); }
    let words = command::words(value).map_or_else(|_| Vec::new(), |(words, _)| words);
    list.extend(words.into_iter().map(|word| word.text));
}

fn done(ok: Option<()>, value: &str) -> Set {
    match ok { Some(()) => Set::Done, None => Set::Ignored(format!("Failed to parse the value, ignoring: {value}")) }
}

fn put<T>(place: &mut T, value: Option<T>) -> Option<()> {
    *place = value?;
    Some(())
}

/// Paths with `-` for one that may be missing, and with `+` for one below the root folder, which is the same here.
fn paths(list: &mut Vec<(String, bool)>, value: &str) -> Option<()> {
    if value.is_empty() { list.clear(); }
    for word in command::words(value).ok()?.0 {
        let (path, missing) = word.text.strip_prefix('-').map_or((word.text.as_str(), false), |path| (path, true));
        let path = path.strip_prefix('+').unwrap_or(path);
        if !path.starts_with('/') { return None; }
        list.push((path.into(), missing));
    }
    Some(())
}

impl Definition {
    pub fn new(name: &Name, load: Load) -> Self {
        let body = match name.kind() {
            "service" => Body::Service(Box::default()),
            "target" => Body::Target,
            "timer" => Body::Timer(Timer::default()),
            "socket" => Body::Socket(Socket::default()),
            _ => Body::Other,
        };
        Self {
            names: BTreeSet::from([name.to_string()]), name: name.clone(), load, file: None, dropins: Vec::new(), stamps: Vec::new(), open: true,
            description: String::new(), documentation: Vec::new(), deps: Deps::new(), default_deps: true, refuse_start: false,
            refuse_stop: false, allow_isolate: false, ignore_on_isolate: false, unneeded: false, limit_interval: 10 * SECOND, limit_burst: 5,
            job_timeout: INFINITY, conditions: Vec::new(), asserts: Vec::new(), not_in_force: Vec::new(), body,
        }
    }

    pub fn deps(&self, kind: Dep) -> impl Iterator<Item = &String> {
        self.deps.get(&kind).into_iter().flatten()
    }

    pub fn depend(&mut self, kind: Dep, on: &str) {
        if !self.names.contains(on) { self.deps.entry(kind).or_default().insert(on.into()); }
    }

    pub fn service(&self) -> Option<&Service> {
        match &self.body { Body::Service(service) => Some(service), _ => None }
    }

    /// Take the text of one file. The log gets a line for each thing that is wrong with it.
    pub fn read(&mut self, path: &Path, text: &[u8], facts: Facts, log: &mut dyn FnMut(String)) {
        let shown = path.display().to_string();
        let items = match bu_unit::text::read(text) {
            Ok(items) => items,
            Err(bu_unit::text::Broken(line, why)) => {
                log(format!("{shown}:{line}: {why}"));
                self.load = Load::Error(format!("{shown}:{line}: {why}"));
                return;
            }
        };
        let mut section = String::new();
        let own = { let kind = self.name.kind(); kind[..1].to_uppercase() + &kind[1..] };
        for (line, item) in items {
            use bu_unit::text::Item;
            let mut say = |text: String| log(format!("{shown}:{line}: {text}"));
            match item {
                Item::Section(name) => {
                    let known = name == own || ["Unit", "Install"].contains(&name.as_str()) || name.starts_with("X-");
                    if !known { say(format!("Unknown section '{name}'. Ignoring.")); }
                    section = if known { name } else { String::new() };
                }
                Item::Outside => say("Assignment outside of section. Ignoring.".into()),
                Item::Bare if !section.is_empty() => say("Missing '=', ignoring line.".into()),
                Item::Set { key, value } if section == "Unit" || section == own => {
                    if key.starts_with("X-") { continue; }
                    let of_unit = section == "Unit";
                    match self.set(of_unit, &key, &value, path, facts, &mut say) {
                        Set::Done => {}
                        Set::NotInForce if asks_nothing(&value) => {}
                        Set::NotInForce => if !self.not_in_force.contains(&key) { self.not_in_force.push(key) },
                        Set::Unknown => say(format!("Unknown key '{key}' in section [{section}], ignoring.")),
                        Set::Ignored(why) => say(format!("{key}=: {why}")),
                        Set::Bad(why) => {
                            say(why.clone());
                            if self.load == Load::Loaded { self.load = Load::Bad(format!("{shown}:{line}: {why}")); }
                        }
                    }
                }
                _ => {}
            }
        }
    }

    fn set(&mut self, of_unit: bool, key: &str, value: &str, path: &Path, facts: Facts, say: &mut dyn FnMut(String)) -> Set {
        let name = self.name.clone();
        let file = self.file.clone().unwrap_or_else(|| path.into());
        let expand = |text: &str| names::expand(text, &name, Some(&file), facts);
        let result = if of_unit { self.set_unit(key, value, &expand, say) } else {
            match &mut self.body {
                Body::Service(service) => match service.set(key, value, &expand, say) {
                    Set::Unknown => service.exec.set(key, value, &expand, say),
                    result => result,
                },
                Body::Timer(timer) => timer.set(key, value, &expand, say),
                Body::Socket(socket) => socket.set(key, value, &expand),
                _ => Set::Unknown,
            }
        };
        match result {
            Set::Unknown if ELSEWHERE.contains(&format!(" {key} ")) => Set::NotInForce,
            result => result,
        }
    }

    fn set_unit(&mut self, key: &str, value: &str, expand: &dyn Fn(&str) -> Result<String, String>, say: &mut dyn FnMut(String)) -> Set {
        let dep = match key {
            "ReloadPropagatedFrom" => Some(Dep::ReloadsFrom),
            "StopPropagatedFrom" => Some(Dep::StopsFrom),
            // An old spelling.
            "BindTo" => Some(Dep::BindsTo),
            _ => DEPS[..13].iter().find(|(_, name, _)| *name == key).map(|(dep, ..)| *dep),
        };
        if let Some(dep) = dep {
            if value.is_empty() {
                // Only a drop-in for these two lists can begin them anew.
                return Set::Done;
            }
            for word in command::words(value).map_or_else(|_| Vec::new(), |(words, _)| words) {
                match expand(&word.text) {
                    Ok(name) => match Name::new(&name).filter(|name| !name.is_template()) {
                        Some(name) => self.depend(dep, name.as_str()),
                        None => say(format!("Failed to add dependency on {name}, ignoring: Invalid argument")),
                    },
                    Err(why) => say(why),
                }
            }
            return Set::Done;
        }
        if let Some((list, kind)) = key.strip_prefix("Condition").map(|kind| (0, kind)).or_else(|| Some((1, key.strip_prefix("Assert")?))) {
            if !CONDITIONS.contains(&kind) { return Set::Unknown; }
            let list = if list == 0 { &mut self.conditions } else { &mut self.asserts };
            if value.is_empty() { list.clear(); return Set::Done; }
            let (triggers, rest) = value.strip_prefix('|').map_or((false, value), |rest| (true, rest.trim_start()));
            let (negated, rest) = rest.strip_prefix('!').map_or((false, rest), |rest| (true, rest.trim_start()));
            return match expand(rest) {
                Err(why) => Set::Ignored(why),
                Ok(value) if (kind.starts_with("Path") || kind.starts_with("File") || kind.starts_with("Directory")) && !value.starts_with('/') =>
                    Set::Ignored(format!("the path is not absolute, ignoring: {value}")),
                Ok(value) => {
                    let kind = if kind == "Version" { "KernelVersion" } else { kind }.into();
                    list.push(Condition { kind, value, triggers, negated });
                    Set::Done
                }
            };
        }
        let flag = |place: &mut bool| done(put(place, truth(value)), value);
        match key {
            "Description" => match expand(value) { Ok(text) => { self.description = text; Set::Done } Err(why) => Set::Ignored(why) },
            "Documentation" => { extend(&mut self.documentation, value); Set::Done }
            "DefaultDependencies" => flag(&mut self.default_deps),
            "RefuseManualStart" => flag(&mut self.refuse_start),
            "RefuseManualStop" => flag(&mut self.refuse_stop),
            "AllowIsolate" => flag(&mut self.allow_isolate),
            "IgnoreOnIsolate" => flag(&mut self.ignore_on_isolate),
            "StopWhenUnneeded" => flag(&mut self.unneeded),
            "StartLimitIntervalSec" | "StartLimitInterval" => done(put(&mut self.limit_interval, span::parse(value)), value),
            "StartLimitBurst" => done(put(&mut self.limit_burst, value.parse().ok()), value),
            "JobTimeoutSec" => done(put(&mut self.job_timeout, span::parse(value).filter(|&span| span > 0)), value),
            _ => Set::Unknown,
        }
    }

    /// What follows from the settings when all files are read: the links to other units that need no words, and whether
    /// the unit can start at all.
    pub fn complete(&mut self, log: &mut dyn FnMut(String)) {
        if self.load != Load::Loaded { return; }
        let name = self.name.clone();
        if self.description.is_empty() { self.description = name.to_string(); }
        let mut refusal = None;
        let mut more: Vec<(Dep, String)> = Vec::new();
        let trigger = |unit: &Option<String>| unit.clone().unwrap_or_else(|| format!("{}.service", name.stem()));
        match &mut self.body {
            Body::Service(service) => {
                let starts = service.commands(Step::Start).len();
                let kind = service.is();
                refusal = if starts == 0 && service.commands(Step::Stop).is_empty() {
                    Some("Service has no ExecStart= or ExecStop=. Refusing.")
                } else if kind != ServiceType::Oneshot && starts == 0 {
                    Some("Service has no ExecStart= setting, which is only allowed for Type=oneshot services. Refusing.")
                } else if kind == ServiceType::Oneshot && starts == 0 && !service.remain {
                    Some("Service has no ExecStart= setting, which is only allowed for RemainAfterExit=yes services. Refusing.")
                } else if kind != ServiceType::Oneshot && starts > 1 {
                    Some("Service has more than one ExecStart= setting, which is only allowed for Type=oneshot services. Refusing.")
                } else if kind == ServiceType::Oneshot && matches!(service.restart, Restart::Always | Restart::OnSuccess) {
                    Some("Service has Restart= set to either always or on-success, which isn't allowed for Type=oneshot services. Refusing.")
                } else {
                    None
                };
                for socket in &service.sockets { more.extend([(Dep::Wants, socket.clone()), (Dep::After, socket.clone())]); }
            }
            Body::Timer(timer) => {
                if timer.triggers.is_empty() { refusal = Some("Timer unit lacks value setting. Refusing."); }
                let unit = trigger(&timer.unit);
                more.extend([(Dep::Triggers, unit.clone()), (Dep::Before, unit.clone())]);
                timer.unit = Some(unit);
            }
            Body::Socket(socket) => {
                if socket.listen.is_empty() {
                    refusal = Some("Unit has no Listen setting (ListenStream=, ListenDatagram=, ListenFIFO=, ...). Refusing.");
                } else if socket.accept && socket.listen.iter().any(|(kind, _)| !matches!(kind, Listen::Stream | Listen::Packet)) {
                    refusal = Some("Unit configured for accepting sockets, but sockets are non-accepting. Refusing.");
                } else if socket.accept && socket.service.is_some() {
                    refusal = Some("Explicit service configuration for accepting socket units not supported. Refusing.");
                }
                if !socket.accept {
                    let unit = trigger(&socket.service);
                    more.extend([(Dep::Triggers, unit.clone()), (Dep::Before, unit.clone())]);
                    socket.service = Some(unit);
                }
            }
            _ => {}
        }
        for (dep, unit) in more { self.depend(dep, &unit); }
        if self.default_deps {
            let calendar = matches!(&self.body, Body::Timer(timer) if timer.triggers.iter().any(|t| matches!(t, Trigger::Calendar(_))));
            let more: &[(Dep, &str)] = match self.body {
                Body::Service(_) => &[(Dep::Requires, "sysinit.target"), (Dep::After, "sysinit.target"), (Dep::After, "basic.target")],
                Body::Timer(_) if calendar => &[
                    (Dep::Requires, "sysinit.target"), (Dep::After, "sysinit.target"), (Dep::Before, "timers.target"),
                    (Dep::After, "time-set.target"), (Dep::After, "time-sync.target"),
                ],
                Body::Timer(_) => &[(Dep::Requires, "sysinit.target"), (Dep::After, "sysinit.target"), (Dep::Before, "timers.target")],
                Body::Socket(_) => &[(Dep::Requires, "sysinit.target"), (Dep::After, "sysinit.target"), (Dep::Before, "sockets.target")],
                _ => &[],
            };
            for (dep, unit) in more { self.depend(*dep, unit); }
            if name.as_str() != "shutdown.target" && !matches!(self.body, Body::Other) {
                self.depend(Dep::Conflicts, "shutdown.target");
                self.depend(Dep::Before, "shutdown.target");
            }
        }
        if let Some(why) = refusal {
            log(format!("{name}: {why}"));
            self.load = Load::Bad(why.into());
        }
        // The log of a service has its own name, and no line has another one.
        if let Body::Service(service) = &self.body {
            let key = "SyslogIdentifier".to_string();
            if service.exec.identifier.as_ref().is_some_and(|word| word != name.stem()) && !self.not_in_force.contains(&key) { self.not_in_force.push(key); }
        }
        if !self.not_in_force.is_empty() {
            log(format!("{name}: not in force here: {}", self.not_in_force.join(", ")));
        }
    }
}

fn statuses(place: &mut Statuses, value: &str) -> Option<()> {
    if value.is_empty() { *place = Statuses::default(); }
    for word in value.split_ascii_whitespace() {
        match names::status_number(word) {
            Some(code) => { place.codes.insert(code); }
            None => { place.signals.insert(names::signal(word)?); }
        }
    }
    Some(())
}

impl Service {
    fn set(&mut self, key: &str, value: &str, expand: &dyn Fn(&str) -> Result<String, String>, say: &mut dyn FnMut(String)) -> Set {
        if let Some((step, _)) = STEPS.iter().find(|(_, name)| *name == key) {
            let list = self.commands.entry(*step).or_default();
            if value.is_empty() { list.clear(); return Set::Done; }
            return match command::commands(value, expand, say) {
                Ok(found) if found.is_empty() => Set::Ignored("no command, ignoring".into()),
                Ok(found) => { list.extend(found); Set::Done }
                // Without one of these commands the service would do something else than its file says.
                Err(why) if list.iter().any(|c| c.ignore) && *step != Step::Start => Set::Ignored(why),
                Err(why) => Set::Bad(why),
            };
        }
        // 0 is no limit for these.
        let wait = || span::parse(value).map(|span| if span == 0 { INFINITY } else { span });
        let ok = match key {
            "Type" => {
                self.kind = Some(match value {
                    "simple" => ServiceType::Simple,
                    "exec" => ServiceType::Exec,
                    "forking" => ServiceType::Forking,
                    "oneshot" => ServiceType::Oneshot,
                    "notify" => ServiceType::Notify,
                    "idle" => ServiceType::Idle,
                    "notify-reload" => return Set::Bad("Type=notify-reload is not done here; use Type=notify with ExecReload=".into()),
                    "dbus" => return Set::Bad("Type=dbus needs a bus, which there is not here".into()),
                    _ => return Set::Ignored(format!("Failed to parse service type, ignoring: {value}")),
                });
                Some(())
            }
            "RemainAfterExit" => put(&mut self.remain, truth(value)),
            "GuessMainPID" => put(&mut self.guess_main, truth(value)),
            "PIDFile" => match expand(value) {
                Ok(path) if path.is_empty() => { self.pid_file = None; Some(()) }
                Ok(path) => { self.pid_file = Some(if path.starts_with('/') { path } else { format!("/run/{path}") }); Some(()) }
                Err(why) => return Set::Ignored(why),
            },
            "Restart" => put(&mut self.restart, match value {
                "no" => Some(Restart::No),
                "always" => Some(Restart::Always),
                "on-success" => Some(Restart::OnSuccess),
                "on-failure" => Some(Restart::OnFailure),
                "on-abnormal" => Some(Restart::OnAbnormal),
                "on-abort" => Some(Restart::OnAbort),
                "on-watchdog" => Some(Restart::OnWatchdog),
                _ => None,
            }),
            "RestartSec" => put(&mut self.restart_delay, span::parse(value)),
            "TimeoutSec" => wait().map(|span| { self.start_timeout = Some(span); self.stop_timeout = span; }),
            "TimeoutStartSec" => wait().map(|span| self.start_timeout = Some(span)),
            "TimeoutStopSec" => put(&mut self.stop_timeout, wait()),
            "RuntimeMaxSec" => put(&mut self.run_limit, wait()),
            "WatchdogSec" => put(&mut self.watchdog, span::parse(value).map(|span| if span == INFINITY { 0 } else { span })),
            "NotifyAccess" => put(&mut self.notify, match value {
                "none" => Some(Some(Notify::None)),
                "main" => Some(Some(Notify::Main)),
                "exec" => Some(Some(Notify::Exec)),
                "all" => Some(Some(Notify::All)),
                _ => None,
            }),
            "SuccessExitStatus" => statuses(&mut self.success, value),
            "RestartPreventExitStatus" => statuses(&mut self.prevent, value),
            "RestartForceExitStatus" => statuses(&mut self.force, value),
            "Sockets" => { extend(&mut self.sockets, value); self.sockets.retain(|name| name.ends_with(".socket")); Some(()) }
            "KillMode" => put(&mut self.kill_mode, match value {
                "control-group" => Some(KillMode::ControlGroup),
                "mixed" => Some(KillMode::Mixed),
                "process" => Some(KillMode::Process),
                "none" => Some(KillMode::None),
                _ => None,
            }),
            "KillSignal" => put(&mut self.kill_signal, names::signal(value)),
            "RestartKillSignal" => names::signal(value).map(|signal| self.restart_signal = Some(signal)),
            "FinalKillSignal" => put(&mut self.final_signal, names::signal(value)),
            "WatchdogSignal" => put(&mut self.watchdog_signal, names::signal(value)),
            "SendSIGHUP" => put(&mut self.hang_up, truth(value)),
            "SendSIGKILL" => put(&mut self.kill, truth(value)),
            "PermissionsStartOnly" if truth(value) == Some(false) => Some(()),
            // The limit of starts once stood here.
            "PermissionsStartOnly" => return Set::NotInForce,
            _ => return Set::Unknown,
        };
        done(ok, value)
    }
}

impl Exec {
    fn stream(value: &str, output: bool, expand: &dyn Fn(&str) -> Result<String, String>) -> Option<Stream> {
        let (kind, rest) = value.split_once(':').unwrap_or((value, ""));
        let path = || expand(rest).ok().filter(|path| path.starts_with('/'));
        Some(match (kind, output) {
            ("null", _) => Stream::Null,
            ("inherit", true) => Stream::Inherit,
            ("tty", true) | ("tty" | "tty-force" | "tty-fail", false) => Stream::Tty,
            ("journal" | "syslog" | "kmsg", true) => Stream::Log(false),
            ("journal+console" | "syslog+console" | "kmsg+console", true) => Stream::Log(true),
            ("socket", _) => Stream::Socket,
            ("fd", _) => Stream::Named(rest.into()),
            ("data", false) => Stream::Data(Vec::new()),
            ("file", _) => Stream::File(path()?),
            ("append", true) => Stream::Append(path()?),
            ("truncate", true) => Stream::Truncate(path()?),
            _ => return None,
        })
    }

    fn set(&mut self, key: &str, value: &str, expand: &dyn Fn(&str) -> Result<String, String>, say: &mut dyn FnMut(String)) -> Set {
        if let Some(limit_name) = key.strip_prefix("Limit") {
            let Some((_, kind)) = LIMITS.iter().find(|(name, _)| *name == limit_name) else { return Set::Unknown };
            let (soft, hard) = value.split_once(':').unwrap_or((value, value));
            let pair = limit(*kind, soft).zip(limit(*kind, hard)).filter(|(soft, hard)| soft <= hard);
            return done(pair.map(|pair| { self.limits.insert(*kind, pair); }), value);
        }
        if let Some(index) = FOLDERS.iter().position(|(name, ..)| *name == key) {
            let mut list = std::mem::take(&mut self.folders[index]);
            if value.is_empty() { list.clear(); }
            for word in value.split_ascii_whitespace() {
                let path = match expand(word) { Ok(path) => path, Err(why) => { say(why); continue } };
                let clean = !path.starts_with('/') && !path.contains(':') && path.split('/').all(|part| !["", ".", ".."].contains(&part));
                if clean { list.push(path); } else { say(format!("{key}= path is not normalized, ignoring: {path}")); }
            }
            self.folders[index] = list;
            return Set::Done;
        }
        if let Some(index) = FOLDERS.iter().position(|(name, ..)| key.strip_suffix("Mode") == Some(name)) {
            return done(put(&mut self.folder_modes[index], mode(value)), value);
        }
        let account = |place: &mut Option<String>| match expand(value) {
            Ok(name) if name.is_empty() => { *place = None; Set::Done }
            Ok(name) if is_account(&name) => { *place = Some(name); Set::Done }
            Ok(name) => Set::Bad(format!("Invalid user/group name or numeric ID: {name}")),
            Err(why) => Set::Bad(why),
        };
        let protection = &mut self.protection;
        let folders = |list: &mut Vec<(String, bool)>| match expand(value) {
            Ok(value) => match paths(list, &value) { Some(()) => Set::Done, None => Set::Bad(format!("not absolute paths: {value}")) },
            Err(why) => Set::Bad(why),
        };
        // A wrong value of what protects must not pass for protection.
        let guard = |place: &mut bool| match truth(value) {
            Some(on) => { *place = on; Set::Done }
            None => Set::NotInForce,
        };
        let ok = match key {
            "User" => return account(&mut self.user),
            "Group" => return account(&mut self.group),
            "SupplementaryGroups" => { extend(&mut self.supplementary, value); Some(()) }
            "DynamicUser" => return match truth(value) {
                Some(false) => Set::Done,
                _ => Set::Bad("DynamicUser= is not done here: name an account with User=".into()),
            },
            "RootImage" => return Set::Bad("RootImage= is not done here".into()),
            "WorkingDirectory" => match expand(value) {
                Err(why) => return Set::Bad(why),
                Ok(path) => {
                    let (path, missing) = path.strip_prefix('-').map_or((path.as_str(), false), |path| (path, true));
                    if path.is_empty() { self.working = None; return Set::Done; }
                    if path != "~" && !path.starts_with('/') { return Set::Bad(format!("WorkingDirectory= is not an absolute path: {path}")); }
                    self.working = Some((path.into(), missing));
                    Some(())
                }
            },
            "RootDirectory" => match expand(value) {
                Ok(path) if path.is_empty() || path == "/" => { self.root = None; Some(()) }
                Ok(path) if path.starts_with('/') => { self.root = Some(path); Some(()) }
                Ok(path) => return Set::Bad(format!("RootDirectory= is not an absolute path: {path}")),
                Err(why) => return Set::Bad(why),
            },
            "Environment" => {
                if value.is_empty() { self.environment.clear(); return Set::Done; }
                match expand(value).map(|value| command::assignments(&value)) {
                    Err(why) => return Set::Ignored(why),
                    Ok(Err(_)) => None,
                    Ok(Ok((set, wrong))) => {
                        for word in wrong { say(format!("Invalid environment assignment, ignoring: {word}")); }
                        self.environment.extend(set);
                        Some(())
                    }
                }
            }
            "EnvironmentFile" => match expand(value) {
                Ok(path) if path.is_empty() => { self.environment_files.clear(); Some(()) }
                Ok(path) => {
                    let (path, missing) = path.strip_prefix('-').map_or((path.as_str(), false), |path| (path, true));
                    path.starts_with('/').then(|| self.environment_files.push((path.into(), missing)))
                }
                Err(why) => return Set::Ignored(why),
            },
            "PassEnvironment" => { extend(&mut self.pass, value); Some(()) }
            "UnsetEnvironment" => { extend(&mut self.unset, value); Some(()) }
            "UMask" => put(&mut self.umask, mode(value)),
            "Nice" => value.parse().ok().filter(|nice| (-20..=19).contains(nice)).map(|nice| self.nice = Some(nice)),
            "OOMScoreAdjust" => value.parse().ok().filter(|adjust| (-1000..=1000).contains(adjust)).map(|adjust| self.oom = Some(adjust)),
            "CPUSchedulingPolicy" => {
                let policy = match value { "other" => 0, "fifo" => 1, "rr" => 2, "batch" => 3, "idle" => 5, _ => return done(None, value) };
                self.policy = Some(policy);
                Some(())
            }
            "CPUSchedulingPriority" => value.parse().ok().filter(|priority| (0..=99).contains(priority)).map(|priority| self.priority = Some(priority)),
            "CPUAffinity" => {
                if value.is_empty() { self.processors.clear(); }
                value.split([' ', ',', '\t']).filter(|part| !part.is_empty()).try_for_each(|part| {
                    let (from, to) = part.split_once('-').unwrap_or((part, part));
                    let (from, to): (usize, usize) = (from.parse().ok()?, to.parse().ok()?);
                    if from > to || to >= 1024 { return None; }
                    self.processors.extend(from..=to);
                    Some(())
                })
            }
            "StandardInput" => match Self::stream(value, false, expand) { Some(Stream::Data(_)) if matches!(self.input, Stream::Data(_)) => Some(()), stream => put(&mut self.input, stream) },
            "StandardOutput" => put(&mut self.output, Self::stream(value, true, expand).map(Some)),
            "StandardError" => put(&mut self.error, Self::stream(value, true, expand).map(Some)),
            "StandardInputText" => match expand(value) {
                Err(why) => return Set::Ignored(why),
                Ok(text) => {
                    if !matches!(self.input, Stream::Data(_)) { self.input = Stream::Data(Vec::new()); }
                    if let Stream::Data(data) = &mut self.input {
                        let words = command::words(&format!("\"{}\"", text.replace('"', "\\\""))).map(|(words, _)| words).unwrap_or_default();
                        if value.is_empty() { data.clear(); } else { data.extend(words.first().map_or(text.as_str(), |word| &word.text).bytes().chain([b'\n'])); }
                    }
                    Some(())
                }
            },
            "StandardInputData" => return Set::NotInForce,
            "TTYPath" => expand(value).ok().filter(|path| path.starts_with("/dev/")).map(|path| self.tty = Some(path)),
            "SyslogIdentifier" => expand(value).ok().map(|name| self.identifier = Some(name).filter(|name| !name.is_empty())),
            "RuntimeDirectoryPreserve" => put(&mut self.preserve, match (value, truth(value)) {
                ("restart", _) => Some(Preserve::Restart),
                (_, Some(true)) => Some(Preserve::Yes),
                (_, Some(false)) => Some(Preserve::No),
                _ => None,
            }),
            "IgnoreSIGPIPE" => truth(value).map(|ignore| self.keep_sigpipe = !ignore),
            "NoNewPrivileges" => return guard(&mut protection.no_new_privileges),
            "CapabilityBoundingSet" | "AmbientCapabilities" => {
                let (negated, names) = value.strip_prefix('~').map_or((false, value), |names| (true, names));
                let (set, unknown) = capabilities(names);
                for name in unknown { say(format!("Failed to parse capability in {key}=, ignoring: {name}")); }
                if key == "AmbientCapabilities" {
                    protection.ambient = if value.is_empty() { 0 } else if negated { protection.ambient & !set } else { protection.ambient | set };
                } else {
                    // The first list says what stays, or what goes of all.
                    let old = protection.bounding;
                    protection.bounding = Some(match (value, negated) {
                        ("", _) => 0,
                        (_, true) => old.unwrap_or(ALL_CAPABILITIES) & !set,
                        _ => old.unwrap_or(0) | set,
                    });
                }
                Some(())
            }
            "PrivateTmp" if value == "disconnected" => { protection.private_tmp = true; Some(()) }
            "PrivateTmp" => return guard(&mut protection.private_tmp),
            "PrivateIPC" => return guard(&mut protection.private_ipc),
            "ProtectHostname" => return guard(&mut protection.hostname),
            "ProtectClock" => return guard(&mut protection.clock),
            "ProtectKernelModules" => return guard(&mut protection.modules),
            "ProtectKernelTunables" => return guard(&mut protection.tunables),
            "ProtectKernelLogs" => return guard(&mut protection.kernel_log),
            // Without namespaces for control groups these two are what the manual page makes of them.
            "ProtectControlGroups" if value == "strict" => { protection.control_groups = true; Some(()) }
            "ProtectControlGroups" if value == "private" => { protection.control_groups = false; return Set::NotInForce; }
            "ProtectControlGroups" => return guard(&mut protection.control_groups),
            "RestrictRealtime" => return guard(&mut protection.realtime),
            "RestrictSUIDSGID" => return guard(&mut protection.set_user_id),
            "LockPersonality" => return guard(&mut protection.personality),
            "MemoryDenyWriteExecute" => return guard(&mut protection.write_execute),
            "ProtectSystem" => {
                protection.system = match (value, truth(value)) {
                    ("full", _) => System::Full,
                    ("strict", _) => System::Strict,
                    (_, Some(true)) => System::Yes,
                    (_, Some(false)) => System::No,
                    _ => return Set::NotInForce,
                };
                Some(())
            }
            "ProtectHome" => {
                protection.home = match (value, truth(value)) {
                    ("read-only", _) => Home::ReadOnly,
                    ("tmpfs", _) => Home::Tmpfs,
                    (_, Some(true)) => Home::Yes,
                    (_, Some(false)) => Home::No,
                    _ => return Set::NotInForce,
                };
                Some(())
            }
            "ReadOnlyPaths" | "ReadOnlyDirectories" => return folders(&mut protection.read_only),
            "ReadWritePaths" | "ReadWriteDirectories" => return folders(&mut protection.read_write),
            "InaccessiblePaths" | "InaccessibleDirectories" => return folders(&mut protection.inaccessible),
            "BindPaths" | "BindReadOnlyPaths" => {
                let read_only = key == "BindReadOnlyPaths";
                if value.is_empty() { protection.binds.clear(); }
                let Ok(value) = expand(value) else { return Set::Bad(format!("wrong specifier: {value}")) };
                for word in value.split_ascii_whitespace() {
                    let (word, missing) = word.strip_prefix('-').map_or((word, false), |word| (word, true));
                    let mut parts = word.split(':');
                    let from = parts.next().unwrap_or("");
                    let to = parts.next().filter(|to| !to.is_empty()).unwrap_or(from);
                    if !from.starts_with('/') || !to.starts_with('/') { return Set::Bad(format!("not absolute paths: {word}")); }
                    protection.binds.push((from.into(), to.into(), missing, read_only));
                }
                Some(())
            }
            "TemporaryFileSystem" => {
                if value.is_empty() { protection.empty.clear(); }
                for word in value.split_ascii_whitespace() {
                    let (path, options) = word.split_once(':').unwrap_or((word, ""));
                    if !path.starts_with('/') { return Set::Bad(format!("not an absolute path: {path}")); }
                    protection.empty.push((path.into(), options.split(',').any(|option| option == "ro")));
                }
                Some(())
            }
            "RestrictAddressFamilies" => {
                let (denied, list) = value.strip_prefix('~').map_or((false, value), |list| (true, list));
                if value.is_empty() { protection.families = None; return Set::Done; }
                let set = protection.families.get_or_insert((!denied, BTreeSet::new()));
                for word in list.split_ascii_whitespace().filter(|word| *word != "none") {
                    let Some((_, family)) = FAMILIES.iter().find(|(name, _)| *name == word) else {
                        // Nothing here has such sockets. A list of what is refused loses nothing by that.
                        say(format!("address family {word} is not known here"));
                        continue;
                    };
                    if set.0 != denied { set.1.insert(*family); } else { set.1.remove(family); }
                }
                Some(())
            }
            "RestrictNamespaces" => {
                let all = NAMESPACES.iter().fold(0, |bits, (_, bit)| bits | bit);
                let (denied, list) = value.strip_prefix('~').map_or((false, value), |list| (true, list));
                protection.namespaces = match truth(value) {
                    Some(on) => if on { all } else { 0 },
                    None => {
                        let mut set = 0;
                        for word in list.split_ascii_whitespace() {
                            match NAMESPACES.iter().find(|(name, _)| *name == word) { Some((_, bit)) => set |= bit, None => return Set::NotInForce }
                        }
                        if denied { protection.namespaces | set } else { all & !set }
                    }
                };
                Some(())
            }
            "SystemCallArchitectures" if value == "native" => { protection.native_calls = true; Some(()) }
            "SystemCallArchitectures" => return Set::NotInForce,
            "SystemCallErrorNumber" => return match value {
                "" | "kill" => { protection.call_error = None; Set::Done }
                "EPERM" => { protection.call_error = Some(1); Set::Done }
                "EACCES" => { protection.call_error = Some(13); Set::Done }
                "ENOSYS" => { protection.call_error = Some(38); Set::Done }
                value => match value.parse() { Ok(number @ 1..=4095) => { protection.call_error = Some(number); Set::Done } _ => Set::NotInForce },
            },
            "SystemCallFilter" => {
                let (denied, list) = value.strip_prefix('~').map_or((false, value), |list| (true, list));
                if value.is_empty() { (protection.calls, protection.calls_lost) = (None, false); return Set::Done; }
                if protection.calls_lost { return Set::NotInForce; }
                // Groups of calls, and an error of its own for a call, are not done.
                if list.contains(['@', ':']) {
                    let allows = protection.calls.as_ref().map_or(!denied, |(allows, _)| *allows);
                    if allows && !denied { (protection.calls, protection.calls_lost) = (None, true); }
                    return Set::NotInForce;
                }
                let set = protection.calls.get_or_insert((!denied, BTreeSet::new()));
                for word in list.split_ascii_whitespace() {
                    if set.0 != denied { set.1.insert(word.into()); } else { set.1.remove(word); }
                }
                Some(())
            }
            _ => return Set::Unknown,
        };
        done(ok, value)
    }
}

impl Timer {
    fn set(&mut self, key: &str, value: &str, expand: &dyn Fn(&str) -> Result<String, String>, say: &mut dyn FnMut(String)) -> Set {
        if let Some(kind) = key.strip_suffix("Sec").and_then(|key| AFTER.iter().find(|name| **name == key)) {
            // An empty value begins all lists of times anew.
            if value.is_empty() { self.triggers.clear(); return Set::Done; }
            return done(span::parse(value).map(|span| self.triggers.push(Trigger::After(kind, span))), value);
        }
        let ok = match key {
            "OnCalendar" => {
                if value.is_empty() { self.triggers.clear(); return Set::Done; }
                match expand(value).ok().and_then(|value| Calendar::parse(&value)) {
                    Some(calendar) => { self.triggers.push(Trigger::Calendar(Box::new(calendar))); Some(()) }
                    None => return Set::Ignored(format!("Failed to parse calendar specification, ignoring: {value}")),
                }
            }
            "AccuracySec" => put(&mut self.accuracy, span::parse(value)),
            "RandomizedDelaySec" => put(&mut self.delay, span::parse(value)),
            "FixedRandomDelay" => put(&mut self.fixed_delay, truth(value)),
            "Persistent" => put(&mut self.persistent, truth(value)),
            "RemainAfterElapse" => put(&mut self.remain, truth(value)),
            "Unit" => match expand(value).ok().and_then(|name| Name::new(&name)) {
                Some(name) if name.kind() == "timer" => { say(format!("Units cannot trigger themselves, ignoring: {name}")); Some(()) }
                Some(name) => { self.unit = Some(name.to_string()); Some(()) }
                None => None,
            },
            _ => return Set::Unknown,
        };
        done(ok, value)
    }
}

/// What `ListenStream=` and the others name.
pub fn address(text: &str) -> Option<Address> {
    if let Some(name) = text.strip_prefix('@') { return (!name.is_empty() && name.len() < 108).then(|| Address::Abstract(name.into())); }
    if text.starts_with('/') { return (text.len() < 108).then(|| Address::Path(text.into())); }
    if let Ok(port) = text.parse::<u16>() { return (port > 0).then_some(Address::Net(None, port)); }
    let address: std::net::SocketAddr = text.parse().ok()?;
    (address.port() > 0).then(|| Address::Net(Some(address.ip()), address.port()))
}

impl Socket {
    fn set(&mut self, key: &str, value: &str, expand: &dyn Fn(&str) -> Result<String, String>) -> Set {
        let kind = match key {
            "ListenStream" => Some(Listen::Stream),
            "ListenDatagram" => Some(Listen::Datagram),
            "ListenSequentialPacket" => Some(Listen::Packet),
            "ListenFIFO" => Some(Listen::Fifo),
            _ => None,
        };
        if let Some(kind) = kind {
            if value.is_empty() { self.listen.clear(); return Set::Done; }
            let address = match expand(value) { Ok(text) => address(&text), Err(why) => return Set::Bad(why) };
            let fits = address.filter(|address| match kind {
                Listen::Fifo => matches!(address, Address::Path(_)),
                Listen::Packet => !matches!(address, Address::Net(..)),
                _ => true,
            });
            return match fits {
                Some(address) => { self.listen.push((kind, address)); Set::Done }
                None => Set::Ignored(format!("Failed to parse address value in '{value}', ignoring")),
            };
        }
        let account = |place: &mut Option<String>| match expand(value) {
            Ok(name) if name.is_empty() => { *place = None; Set::Done }
            Ok(name) if is_account(&name) => { *place = Some(name); Set::Done }
            Ok(name) => Set::Bad(format!("Invalid user/group name or numeric ID: {name}")),
            Err(why) => Set::Bad(why),
        };
        let ok = match key {
            "SocketUser" => return account(&mut self.user),
            "SocketGroup" => return account(&mut self.group),
            "SocketMode" => put(&mut self.mode, mode(value)),
            "DirectoryMode" => put(&mut self.folder_mode, mode(value)),
            "Accept" => put(&mut self.accept, truth(value)),
            "Backlog" => put(&mut self.backlog, value.parse().ok()),
            "MaxConnections" => put(&mut self.connections, value.parse().ok()),
            "TriggerLimitIntervalSec" => put(&mut self.limit_interval, span::parse(value)),
            "TriggerLimitBurst" => value.parse().ok().map(|burst| self.limit_burst = Some(burst)),
            "RemoveOnStop" => put(&mut self.remove, truth(value)),
            "FileDescriptorName" => {
                let fine = !value.is_empty() && value.len() < 256 && value.bytes().all(|b| (b' '..0x7f).contains(&b) && b != b':');
                (fine || value.is_empty()).then(|| self.name = Some(value.to_string()).filter(|_| fine))
            }
            "Symlinks" => { extend(&mut self.links, value); self.links.retain(|path| path.starts_with('/')); Some(()) }
            "BindIPv6Only" => put(&mut self.ipv6_only, match value { "default" => Some(None), "both" => Some(Some(false)), "ipv6-only" => Some(Some(true)), _ => None }),
            "ReusePort" => put(&mut self.reuse_port, truth(value)),
            "KeepAlive" => put(&mut self.keep_alive, truth(value)),
            "NoDelay" => put(&mut self.no_delay, truth(value)),
            "PassCredentials" => put(&mut self.credentials, truth(value)),
            "Service" => expand(value).ok().and_then(|name| Name::new(&name)).filter(|name| name.kind() == "service")
                .map(|name| self.service = Some(name.to_string())),
            // Commands around the socket and everything that keeps a program down would have to hold for them.
            _ if key.starts_with("Exec") => return Set::Bad(format!("{key}= is not done for sockets here")),
            _ => return Set::Unknown,
        };
        done(ok, value)
    }
}
