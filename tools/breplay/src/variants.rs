//! Host declarations live beside the manifest so guest replay and capture
//! continue to use the original cases and goldens.
use crate::{host, Operation, Outcome, Reason, Result};
use bu_case::{Case, Goldens, Stdout, Suite, MAX_OUTPUT};
use std::{
    collections::{BTreeMap, BTreeSet},
    env,
    ffi::{OsStr, OsString},
    fs::{self, File},
    io::{self, Read},
    path::Path,
    process::Command,
};

#[derive(Default)]
pub struct Variant<'a> {
    stdout: bool,
    stderr: bool,
    nice: bool,
    stty: bool,
    argv: Option<Vec<OsString>>,
    creates: Vec<&'a OsStr>,
    refused: bool,
    pub unsupported: Option<Reason>,
    pub missing_on_host: bool,
    pub unprivileged: bool,
    mount_root: bool,
    pub query: bool,
    pub account: Option<&'static str>,
}

#[test]
fn replay_stty_native_outcomes() {
    // Cross-built tests run from the package directory on the guest.
    let path = env::current_dir()
        .unwrap()
        .join("../../userland/stty/suite");
    let suite = Suite::parse(&fs::read_to_string(path.join("manifest.json")).unwrap()).unwrap();
    let mut variants = load(&path, &suite).unwrap();
    for (id, accepted, text) in [
        (
            "parenb",
            cfg!(any(target_os = "macos", target_os = "freebsd")),
            "Invalid argument",
        ),
        (
            "input",
            cfg!(target_os = "linux"),
            "invalid argument ‘iuclc’",
        ),
    ] {
        let case = suite.cases.iter().find(|c| c.id == id).unwrap();
        let expected = variants
            .remove(id)
            .unwrap_or_default()
            .goldens(&path, case)
            .unwrap();
        assert_eq!(expected.status, if accepted { "0" } else { "1" });
        assert_eq!(expected.err.is_empty(), accepted);
        if !accepted {
            assert!(std::str::from_utf8(&expected.err).unwrap().contains(text));
        }
    }
}

#[test]
fn host_prefix_keeps_the_shared_checks() {
    let path = env::current_dir().unwrap().join("../../userland/df/suite");
    let suite = Suite::parse(&fs::read_to_string(path.join("manifest.json")).unwrap()).unwrap();
    for id in ["types", "inodes"] {
        let case = suite.cases.iter().find(|c| c.id == id).unwrap();
        let shared = Goldens::for_case(&path, case).unwrap().out;
        let host = fs::read(path.join(format!("hosts/freebsd/{id}.out"))).unwrap();
        // Only the padding may differ, up to the last byte checked.
        let words = |bytes: &[u8]| -> Vec<String> {
            let text = std::str::from_utf8(bytes).unwrap();
            text.split(' ')
                .filter(|w| !w.is_empty())
                .map(String::from)
                .collect()
        };
        assert_eq!(words(&host), words(&shared), "{id}");
        let declared = Variant {
            stdout: true,
            ..Variant::default()
        };
        assert_eq!(declared.prefix(case, &host), Some(host.len()));
        assert_eq!(Variant::default().prefix(case, &host), Some(shared.len()));
        // An empty host file still has to meet a byte of output.
        assert_eq!(declared.prefix(case, b""), Some(1));
    }
}

pub fn load<'a>(dir: &Path, suite: &'a Suite) -> Result<BTreeMap<&'a str, Variant<'a>>> {
    let mut variants = BTreeMap::new();
    let text = match fs::read_to_string(dir.join("hosts.tsv")) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(variants),
        result => result.op("read hosts.tsv")?,
    };
    for line in text.lines() {
        let mut fields = line.split('\t');
        let id = fields.next().unwrap();
        let declaration = (fields.next(), fields.next(), fields.next());
        // The handoff needs its own disposable root. Its guest declaration
        // describes an external check and cannot exempt a manifest case.
        if let ("switch_root", "handoff", (Some("guest-unsupported"), Some(reason), None)) =
            (suite.program.as_str(), id, declaration)
        {
            reason
                .strip_prefix("guest lacks the facility (#")
                .and_then(|s| s.strip_suffix(')'))
                .and_then(|n| n.parse::<std::num::NonZeroU32>().ok())
                .ok_or_else(|| format!("hosts.tsv: invalid declaration {line:?}"))?;
            continue;
        }
        let case = suite
            .cases
            .iter()
            .find(|c| c.id == id)
            .ok_or_else(|| format!("hosts.tsv: unknown case {id}"))?;
        let variant = variants
            .entry(case.id.as_str())
            .or_insert_with(Variant::default);
        match declaration {
            (Some("stdout"), Some(os @ ("linux" | "macos" | "freebsd")), None) => {
                variant.stdout |= os == env::consts::OS;
            }
            (Some("stderr"), Some(os @ ("linux" | "macos" | "freebsd")), None) => {
                variant.stderr |= os == env::consts::OS;
            }
            (Some("nice"), Some("inherited"), None)
                if suite.program == "nice" && case.argv.last().is_some_and(|a| a == "nice") =>
            {
                variant.nice = true;
            }
            (Some("stty"), Some(os @ ("macos" | "freebsd")), None)
                if suite.program == "stty" && case.script.is_some() =>
            {
                variant.stty |= os == env::consts::OS;
            }
            (Some(field @ ("macos-stty-save" | "freebsd-stty-save")), Some(value), None)
                if suite.program == "stty" && case.script.is_some() =>
            {
                // Require a saved mode word on both sides so a variant
                // cannot introduce a path or switch after fixture checks.
                let mut argv = case.argv.clone();
                let last = argv.last_mut().ok_or("missing stty restore operand")?;
                let saved = |s: &str| {
                    s.contains(':') && s.split(':').all(|f| u32::from_str_radix(f, 16).is_ok())
                };
                if !last.to_str().is_some_and(saved) || !saved(value) {
                    return Err(format!("{id}: invalid saved terminal modes").into());
                }
                if field.strip_suffix("-stty-save") == Some(env::consts::OS) {
                    *last = value.into();
                    variant.argv = Some(argv);
                }
            }
            (Some("create"), Some(index), None) => {
                let name = if index == "tree" {
                    // An archive header can supply the output name instead of argv.
                    if case.tree.len() != 1 {
                        return Err(format!("{id}: expected one output path").into());
                    }
                    case.tree.keys().next().unwrap().as_os_str()
                } else if index == "tree-bytes" {
                    let mut names = case.tree.keys().filter(|path| path.to_str().is_none());
                    let name = names.next().ok_or("missing byte filename")?;
                    if names.next().is_some() {
                        return Err(format!("{id}: ambiguous byte filename").into());
                    }
                    name.as_os_str()
                } else {
                    case.argv
                        .get(index.parse::<usize>()?)
                        .ok_or_else(|| format!("{id}: missing output argument {index}"))?
                        .as_os_str()
                };
                // A single component keeps fixture symlinks out of the parent path.
                if Path::new(name).file_name() != Some(name) {
                    return Err(format!("{id}: expected a single output filename").into());
                }
                variant.creates.push(name);
            }
            (Some("refused-name"), Some(os @ ("linux" | "macos" | "freebsd")), None) => {
                variant.refused |= os == env::consts::OS;
            }
            (
                Some(
                    field @ ("unsupported"
                    | "linux-unsupported"
                    | "macos-unsupported"
                    | "freebsd-unsupported"),
                ),
                Some(reason),
                None,
            ) => {
                let reason = Reason::parse(reason)
                    .ok_or_else(|| format!("{id}: unknown reason {reason:?}"))?;
                let os = field.strip_suffix("-unsupported");
                if os.is_none_or(|os| os == env::consts::OS) {
                    if variant.unsupported.replace(reason).is_some() {
                        return Err(format!("{id}: more than one reason").into());
                    }
                    variant.missing_on_host = os.is_some() && reason == Reason::MissingFacility;
                }
            }
            // The manifest marks a whole suite for root. This case ends before
            // any privileged call, so the host name must stay as it was.
            // inherited-name puts the host's own name in place of the one
            // that the guest fixture sets first.
            (Some("run"), Some(name @ ("unprivileged" | "inherited-name")), None)
                if case.env.contains_key("BTEST_ROOT")
                    && !case.env.contains_key("BTEST_HOST_EXPECT")
                    && case.env.contains_key("BTEST_HOST_INITIAL")
                        == (name == "inherited-name") =>
            {
                variant.unprivileged = true;
            }
            // The guest mounts a scratch UFS. The host can query its own
            // root mount without granting the child mount privileges.
            (Some("mount"), Some("root"), None)
                if suite.program == "mountpoint"
                    && (case.argv == ["-q", "mnt"] || case.argv == ["-d", "mnt"]) =>
            {
                variant.unprivileged = true;
                variant.mount_root = true;
                variant.argv = Some(vec![case.argv[0].clone(), "/".into()]);
            }
            // The host's own tools answer these in place of the guest golden.
            (Some("query"), Some("inherited"), None)
                if matches!(suite.program.as_str(), "hostname" | "dnsdomainname")
                    && case.env.contains_key("BTEST_ROOT") =>
            {
                variant.query = true;
            }
            (Some("account"), Some("inherited"), None) if case.argv.is_empty() => {
                variant.account = Some(match suite.program.as_str() {
                    // The pseudoterminal belongs to the account that opened it.
                    "whoami" | "logname" => "-un",
                    "groups" => "-Gn",
                    _ => return Err(format!("{id}: no account query").into()),
                });
            }
            _ => return Err(format!("hosts.tsv: invalid declaration {line:?}").into()),
        }
        if variant.stdout && (variant.stty || variant.nice) || variant.stderr && variant.stty {
            return Err(format!("{id}: conflicting output variants").into());
        }
    }
    Ok(variants)
}

/// Cases where the host answers a query that the shared golden refuses. The
/// last query wins, so only a lone option shows its own effect.
pub fn answered<'a>(suite: &'a Suite, variants: &BTreeMap<&str, Variant<'_>>) -> BTreeSet<&'a str> {
    suite
        .cases
        .iter()
        .filter(|c| c.argv.len() == 1 && variants.get(c.id.as_str()).is_some_and(|v| v.query))
        .map(|c| c.id.as_str())
        .collect()
}

fn tool(path: &str, args: &[OsString]) -> Result<Vec<u8>> {
    let result = Command::new(path).args(args).output().op("run host tool")?;
    if !result.status.success() || !result.stderr.is_empty() {
        return Err(format!("{path} {args:?}: {}", result.status).into());
    }
    Ok(result.stdout)
}

/// hostname(1) on macOS and FreeBSD has no -I. ifconfig(8) lists the same
/// addresses under each interface. hostname -I omits the loopback interface
/// and IPv6 link-local addresses, and puts a space after each address.
#[cfg(not(target_os = "linux"))]
fn interfaces() -> Result<Vec<u8>> {
    let text = String::from_utf8(tool("/sbin/ifconfig", &["-a".into()])?)?;
    let mut out = String::new();
    let mut loopback = false;
    for line in text.lines() {
        if !line.starts_with(char::is_whitespace) {
            loopback = line.contains("LOOPBACK");
            continue;
        }
        let mut words = line.split_ascii_whitespace();
        if loopback || !matches!(words.next(), Some("inet" | "inet6")) {
            continue;
        }
        let word = words.next().ok_or("ifconfig: missing address")?;
        let address: std::net::IpAddr = word.split('%').next().unwrap().parse()?;
        if !matches!(address, std::net::IpAddr::V6(v6) if v6.is_unicast_link_local()) {
            out.push_str(&format!("{address} "));
        }
    }
    out.push('\n');
    Ok(out.into_bytes())
}

/// The first name that getent(1) lists after an address, or its domain.
#[cfg(any(test, target_os = "freebsd"))]
fn resolved(table: &str, domain: bool) -> Option<String> {
    let name = table.lines().next()?.split_ascii_whitespace().nth(1)?;
    let name = if domain {
        name.split_once('.').map_or("", |(_, rest)| rest)
    } else {
        name
    };
    // hostname(1) prints no line for an empty domain.
    Some(if name.is_empty() {
        String::new()
    } else {
        format!("{name}\n")
    })
}

#[test]
fn resolver_name_and_domain() {
    let table = "192.0.2.4      node.a.example node\n192.0.2.5      other.example\n";
    assert_eq!(resolved(table, false).unwrap(), "node.a.example\n");
    assert_eq!(resolved(table, true).unwrap(), "a.example\n");
    assert_eq!(resolved("::1\t\tlocalhost\n", true).unwrap(), "");
    assert_eq!(resolved("192.0.2.4\n", false), None);
    assert_eq!(resolved("", false), None);
}

fn host_name(argv: &[OsString]) -> Result<Vec<u8>> {
    #[cfg(target_os = "linux")]
    return tool("/usr/bin/hostname", argv);
    #[cfg(not(target_os = "linux"))]
    if argv
        .last()
        .is_some_and(|a| a == "-I" || a == "--all-ip-addresses")
    {
        return interfaces();
    }
    #[cfg(target_os = "macos")]
    if argv.last().is_some_and(|a| a == "-f") {
        // Here hostname(1) -f prints the node name. The option under test
        // prints the resolver's name, which dscacheutil(1) reports.
        let query = ["-q", "host", "-a", "name"].map(OsString::from);
        let mut node = tool("/usr/bin/uname", &["-n".into()])?;
        node.pop();
        let mut args = Vec::from(query);
        args.push(std::os::unix::ffi::OsStringExt::from_vec(node));
        let text = tool("/usr/bin/dscacheutil", &args)?;
        let name = text
            .split(|&b| b == b'\n')
            .find_map(|line| line.strip_prefix(b"name: "))
            .ok_or("the resolver does not know this host")?;
        return Ok([name, b"\n"].concat());
    }
    #[cfg(target_os = "freebsd")]
    if let Some(flag) = argv.last().filter(|a| *a == "-f" || *a == "-d") {
        // Here hostname(1) prints the node name for -f and trims it for -d.
        // The options under test ask the resolver, which getent(1) reports.
        let mut node = tool("/usr/bin/uname", &["-n".into()])?;
        node.pop();
        let name = std::os::unix::ffi::OsStringExt::from_vec(node);
        let table = String::from_utf8(tool("/usr/bin/getent", &["hosts".into(), name])?)?;
        return Ok(resolved(&table, flag == "-d")
            .ok_or("the resolver does not know this host")?
            .into_bytes());
    }
    #[cfg(not(target_os = "linux"))]
    {
        tool("/bin/hostname", argv)
    }
}

/// btest's hostname fixture makes the same uname(2) check in the guest.
pub fn keep_name<T>(
    query: impl Fn() -> io::Result<OsString>,
    run: impl FnOnce() -> Result<T>,
) -> Result<T> {
    let before = query().op("read host name")?;
    let result = run();
    if query().op("read host name")? != before {
        return Err("the host name changed during the case".into());
    }
    result
}

impl Variant<'_> {
    pub fn args<'a>(&'a self, case: &'a Case) -> &'a [OsString] {
        self.argv.as_deref().unwrap_or(&case.argv)
    }

    /// How much stdout to read before closing it. A host's own capture can be
    /// longer than the shared one, so its length decides how far to check.
    pub fn prefix(&self, case: &Case, expected: &[u8]) -> Option<usize> {
        match case.stdout {
            Stdout::Prefix(_) if self.stdout => Some(expected.len().max(1)),
            Stdout::Prefix(n) => Some(n),
            _ => None,
        }
    }

    pub fn goldens(&self, suite: &Path, case: &Case) -> Result<Goldens> {
        self.goldens_with_priority(suite, case, host::priority)
    }

    pub(super) fn goldens_with_priority(
        &self,
        suite: &Path,
        case: &Case,
        priority: fn() -> io::Result<(i32, i32)>,
    ) -> Result<Goldens> {
        let mut golden = Goldens::for_case(suite, case)?;
        if self.mount_root && case.argv[0] == "-d" {
            use std::os::unix::fs::MetadataExt;
            if golden.out != b"{device}\n" {
                return Err("expected mount device placeholder".into());
            }
            let dev = fs::metadata("/")?.dev();
            #[cfg(target_os = "linux")]
            let (major, minor) = (
                ((dev >> 8) & 4095) | ((dev >> 32) & 0xfffff000),
                (dev & 255) | ((dev >> 12) & 0xffffff00),
            );
            #[cfg(not(target_os = "linux"))]
            let (major, minor) = (bu_sys::device::major(dev), bu_sys::device::minor(dev));
            golden.out = format!("{major}:{minor}\n").into_bytes();
        }
        if self.query {
            golden.out = host_name(&case.argv)?;
            golden.err.clear();
            golden.status = "0".into();
        }
        if self.nice {
            // The 3 nested nice captures in #3996 start at priority 0.
            // getpriority(2) supplies the inherited baseline before launch.
            let delta: i32 = std::str::from_utf8(&golden.out)?
                .strip_suffix('\n')
                .ok_or("missing nice newline")?
                .parse()?;
            if !(0..=19).contains(&delta) || golden.out != format!("{delta}\n").as_bytes() {
                return Err("expected a canonical nonnegative nice capture".into());
            }
            let (inherited, maximum) = priority().op("getpriority")?;
            let expected = (inherited + delta).min(maximum);
            golden.out = format!("{expected}\n").into_bytes();
        }
        if let Some(query) = self.account {
            // The capture names the guest's account. POSIX id(1) on this host
            // names the invoking one, independently of our lookup.
            if golden.out != b"btest\n" {
                return Err("expected the guest account capture".into());
            }
            let id = Command::new("/usr/bin/id")
                .arg(query)
                .output()
                .op("run id")?;
            if !id.status.success() || id.stdout.len() < 2 {
                return Err(format!("id {query} failed: {}", id.status).into());
            }
            golden.out = id.stdout;
        }
        if self.stty {
            let native = Goldens::load(&suite.join("hosts").join(env::consts::OS), &case.id)?;
            golden.out = native.out;
            golden.err = native.err;
            golden.status = native.status;
        }
        for (declared, extension, expected) in [
            (self.stdout, "out", &mut golden.out),
            (self.stderr, "err", &mut golden.err),
        ] {
            if !declared {
                continue;
            }
            let path = suite
                .join("hosts")
                .join(env::consts::OS)
                .join(format!("{}.{extension}", case.id));
            let file = File::open(&path).map_err(|e| format!("{}: {e}", path.display()))?;
            expected.clear();
            file.take(MAX_OUTPUT as u64 + 1)
                .read_to_end(expected)
                .op("read host golden")?;
            if expected.len() > MAX_OUTPUT {
                return Err("host golden exceeds 1 MiB".into());
            }
        }
        // Expand fields in the selected template, including a hosts.tsv override.
        // The host's uname(1) is the oracle, independently of our uname(2).
        crate::compare::system(&mut golden.out, |field| {
            let mut out =
                tool("/usr/bin/uname", &[format!("-{field}").into()]).map_err(|e| e.to_string())?;
            match out.pop() {
                Some(b'\n') => Ok(out),
                _ => Err("uname printed no line".into()),
            }
        })?;
        Ok(golden)
    }

    /// The file system refused a name. It counts only where the suite says so.
    pub fn refused_name(&self) -> Result<Outcome> {
        if self.refused {
            Ok(Outcome::RefusedName)
        } else {
            Err("the file system refused a name, and hosts.tsv does not declare it".into())
        }
    }

    pub fn names_supported(&self, dir: &Path) -> Result<bool> {
        let mut supported = true;
        for name in &self.creates {
            let path = dir.join(name);
            match File::create_new(&path) {
                Ok(_) => fs::remove_file(path).op("unlink output name probe")?,
                Err(e) if host::invalid_name(&e) => supported = false,
                Err(e) => return Err(format!("create {name:?}: {e}").into()),
            }
        }
        Ok(supported)
    }
}
