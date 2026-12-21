// Byte conversions that need unsafe code come from bu-sys (DEV-498).
#![forbid(unsafe_code)]
use bu_case::{Case, Fixture, Goldens, Stdout, Suite, MAX_OUTPUT};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use tempfile::{tempdir, NamedTempFile};
use wait_timeout::ChildExt;
mod accounts;
mod battery;
mod cross;
use cross::Support;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const DEBIAN: &str =
    "debian@sha256:e67eeead736ff7bbe258ef088bff683635c561b1fcfefad0806c1df4ab49ce0e";

enum Oracle {
    Brew(PathBuf),
    Debian(String),
    Linux {
        path: String,
        image: String,
        version: String,
    },
}

/// The pinned Linux reference image's immutable ID: `BCAPTURE_LINUX_IMAGE`
/// when set (it must already be a complete ID), else the local tag's.
fn linux_image() -> Result<String> {
    let pinned = std::env::var_os("BCAPTURE_LINUX_IMAGE");
    let reference = pinned
        .as_deref()
        .unwrap_or_else(|| std::ffi::OsStr::new("breenix-bcapture-linux"));
    let output = Command::new("docker")
        .args(["image", "inspect", "--format", "{{.Id}}"])
        .arg(reference)
        .output()?;
    let image = std::str::from_utf8(&output.stdout)?.trim();
    if !output.status.success()
        || (pinned.is_some() && reference != image)
        || !image
            .strip_prefix("sha256:")
            .is_some_and(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        return Err("build breenix-bcapture-linux from linux.Dockerfile first".into());
    }
    Ok(image.into())
}

/// docker(1) mounts tmpfs with noexec unless told otherwise.
fn container(exec: bool) -> Command {
    let mut cmd = Command::new("docker");
    cmd.args([
        "run",
        "--rm",
        "-i",
        "--network=none",
        "--read-only",
        "--cap-drop=ALL",
        "--security-opt=no-new-privileges",
        "--pids-limit=16",
        "--tmpfs=/tmp",
        if exec {
            "--tmpfs=/work:size=64m,exec"
        } else {
            "--tmpfs=/work:size=64m"
        },
    ]);
    cmd
}

impl Oracle {
    fn new(binary: &str, debian: bool) -> Result<Self> {
        let name = match binary {
            "gawk" => "awk",
            "bracket" => "[",
            _ => binary,
        };
        if debian {
            let name = if name == "awk" { "gawk" } else { name };
            return Ok(Self::Debian(format!("/usr/bin/{name}")));
        }
        if matches!(name, "xargs" | "env" | "nice" | "nohup") {
            return Err(format!("{name} can launch host commands, use --debian").into());
        }
        let formula = match name {
            "bc" | "dc" => "bc",
            "find" | "locate" | "updatedb" => "findutils",
            "grep" | "egrep" | "fgrep" => "grep",
            "sed" => "gnu-sed",
            "awk" => "gawk",
            "diff" | "diff3" | "sdiff" | "cmp" => "diffutils",
            "clear" | "reset" | "tput" | "tset" => "ncurses",
            "which" => "gnu-which",
            "tree" => "tree",
            _ => "coreutils",
        };
        let executable = if matches!(
            name,
            "bc" | "dc" | "clear" | "reset" | "tput" | "tset" | "tree"
        ) {
            name.to_owned()
        } else {
            format!("g{name}")
        };
        let custom = std::env::var("HOMEBREW_PREFIX").ok();
        for prefix in custom
            .iter()
            .map(String::as_str)
            .chain(["/opt/homebrew", "/usr/local"])
        {
            let path = Path::new(prefix).join(format!("opt/{formula}/bin/{executable}"));
            if path.is_file() {
                return Ok(Self::Brew(path));
            }
        }
        Err(format!("install Homebrew {formula} for {executable}").into())
    }

    fn linux(binary: &str) -> Result<Self> {
        let image = linux_image()?;
        let image = image.as_str();
        let name = match binary {
            "awk" => "gawk",
            "bracket" => "[",
            "psh" => "bash",
            "mkfs-minix" => "mkfs.minix",
            "mkfs-fat" => "mkfs.fat",
            "fsck-fat" => "fsck.fat",
            "fsck-msdos" => "fsck.msdos",
            "fsck-vfat" => "fsck.vfat",
            "mkfs-msdos" => "mkfs.msdos",
            "mklost-found" => "mklost+found",
            "cxxfilt" => "c++filt",
            "mkfs-vfat" => "mkfs.vfat",
            "mkfs-ext2" => "mkfs.ext2",
            "fsck-ext2" => "fsck.ext2",
            "fsck-minix" => "fsck.minix",
            _ => binary,
        };
        // Resolve the actual file (including administrative tools) and its
        // installed package. Some commands have no version flag.
        let info = container(false)
            .args([
                image,
                "/bin/sh",
                "-c",
                include_str!("linux.sh"),
                "bcapture",
                name,
            ])
            .stdin(Stdio::null())
            .output()?;
        if !info.status.success() {
            return Err(format!(
                "cannot identify Linux package for {name}: {}",
                std::str::from_utf8(&info.stderr)?
            )
            .into());
        }
        let (path, version) = std::str::from_utf8(&info.stdout)?
            .trim_end()
            .split_once('\t')
            .ok_or("missing Linux tool version")?;
        if version.contains(['\t', '\n']) || !version.bytes().any(|b| b.is_ascii_digit()) {
            return Err("invalid Linux tool version".into());
        }
        if let Some(package) = version.strip_prefix("coreutils ") {
            let release = include_str!("../../../userland/COREUTILS-REFERENCE").trim();
            if package.split('-').next() != Some(release) {
                return Err(format!("expected coreutils {release}, found {version}").into());
            }
        }
        Ok(Self::Linux {
            path: path.into(),
            image: image.into(),
            version: version.into(),
        })
    }

    fn image(&self) -> &str {
        if let Self::Linux { image, .. } = self {
            return image;
        }
        match self.name() {
            // The optional column image adds bsdextrautils to bookworm-slim.
            "column" => option_env!("BCAPTURE_COLUMN_IMAGE").unwrap_or(DEBIAN),
            "cal" => "breenix-p2c-util",
            "patch" => "breenix-w2f-patch",
            "hexdump" | "hd" | "xxd" | "dos2unix" | "unix2dos" | "strings" | "getopt" => {
                "breenix-p2c-oracle"
            }
            _ => DEBIAN,
        }
    }

    fn name(&self) -> &str {
        self.path().rsplit('/').next().unwrap()
    }

    fn path(&self) -> &str {
        match self {
            Self::Brew(path) => path.to_str().unwrap(),
            Self::Debian(path) | Self::Linux { path, .. } => path,
        }
    }

    fn command(
        &self,
        scratch: &Path,
        case: Option<&Case>,
        support: Option<&Support>,
    ) -> Result<Command> {
        let mut env = vec![
            match self.path() {
                "/usr/sbin/mkfs" | "/usr/sbin/fsck" => "PATH=/usr/sbin:/usr/bin:/bin",
                _ => "PATH=/usr/bin:/bin",
            }
            .to_owned(),
            "HOME=.".into(),
            "TZ=UTC".into(),
        ];
        let mut locale = "C.UTF-8";
        let mut native = Vec::new();
        if let Some(case) = case {
            for (key, value) in &case.env {
                if value.to_str().is_none() {
                    if matches!(key.as_str(), "PATH" | "HOME" | "TZ" | "LC_ALL" | "TMPDIR")
                        || key.starts_with("DYLD_")
                        || key.starts_with("LD_")
                        || matches!(self, Self::Debian(_))
                    {
                        return Err(format!("unsupported native value for {key}").into());
                    }
                    native.push((key, value));
                    continue;
                }
                let value = value.to_str().unwrap();
                // The Linux image has one more locale, for message catalogs. An
                // empty value lets the other variables choose.
                let known = matches!(value, "C" | "C.UTF-8")
                    || matches!(self, Self::Linux { .. }) && matches!(value, "" | "fr_FR.UTF-8");
                if key == "LC_ALL" && known {
                    locale = value;
                } else if matches!(key.as_str(), "PATH" | "HOME" | "TZ" | "LC_ALL") {
                    if !env.contains(&format!("{key}={value}")) {
                        return Err(format!("cannot override {key}").into());
                    }
                } else if key == "TMPDIR" {
                    return Err("TMPDIR is reserved for scratch files".into());
                } else if key.starts_with("DYLD_") || key.starts_with("LD_") {
                    return Err("loader variables are unsupported".into());
                } else {
                    env.push(format!("{key}={value}"));
                }
            }
        }
        env.push(format!("LC_ALL={locale}"));
        match self {
            Self::Brew(path) => {
                let mut cmd = Command::new("/usr/bin/sandbox-exec");
                cmd.current_dir(scratch).env_clear().envs(native);
                for entry in env {
                    let (key, value) = entry.split_once('=').unwrap();
                    cmd.env(key, value);
                }
                // Keep sort's spill files out of the fixture directory.
                let tmp = scratch.with_file_name("tmp");
                cmd.env("TMPDIR", &tmp)
                    .arg("-D")
                    .arg(format!("ORACLE={}", path.canonicalize()?.display()))
                    .arg("-D")
                    .arg(format!("TMP={}", tmp.display()))
                    .arg("-D")
                    .arg(format!("ROOT={}", scratch.display()))
                    .arg("-p")
                    .arg(
                        r#"(version 1)
                        (allow default)
                        (deny network* process-fork process-exec file-write*)
                        (allow process-exec (literal (param "ORACLE")))
                        (allow file-write* (subpath (param "ROOT"))
                            (subpath (param "TMP")) (literal "/dev/null"))"#,
                    )
                    .arg(path);
                Ok(cmd)
            }
            Self::Debian(path) | Self::Linux { path, .. } => {
                // A shell's cases also run the scripts in their fixtures.
                // The loader must be able to map executable segments of the
                // trusted version fixture even when tracing dependencies.
                let process = case.is_some_and(|c| c.env.contains_key("BTEST_PROCESS"));
                if process && !matches!(self, Self::Linux { .. }) {
                    return Err("process fixtures require --linux".into());
                }
                let mut cmd = container(
                    process
                        || matches!(self.name(), "bash" | "run-parts")
                        || self.name() == "ldd" && case.is_some_and(|c| c.id == "versions"),
                );
                // Only these shadow tools need chroot into the private copy.
                if accounts::rooted(self.name())
                    && case.is_some_and(|c| accounts::fixture_root(&c.argv))
                {
                    cmd.arg("--cap-add=SYS_CHROOT");
                }
                // PAM needs its binary modules outside the scratch tree.
                // Put the fixture at the root of this disposable container.
                let account_root = matches!(self.name(), "newusers" | "groupmems")
                    && case.is_some_and(|c| accounts::fixture_root(&c.argv));
                if account_root {
                    cmd.arg("--tmpfs=/etc:mode=0755,size=4m");
                }
                // GNU traceroute listens for UDP errors on a raw ICMP socket.
                // Keep this capture in the private loopback-only namespace.
                if path == "/usr/bin/traceroute"
                    && case.is_some_and(|c| {
                        c.id == "udp"
                            && c.env.contains_key("LOOPBACK_PEER")
                            && c.argv.last().is_some_and(|s| {
                                s.to_str().and_then(|v| v.parse().ok())
                                    == Some(std::net::Ipv4Addr::LOCALHOST)
                            })
                    })
                {
                    cmd.arg("--cap-add=NET_RAW");
                }
                // Both daemons lock their pid file, including in no-action mode.
                if matches!(
                    path.as_str(),
                    "/usr/sbin/watchdog" | "/opt/records/shutdown"
                ) {
                    cmd.arg("--tmpfs=/run:mode=0755,size=1m");
                }
                // The privilege commands change identity only as root. A
                // BTEST_ROOT case gets the two identity capabilities and the
                // audit write PAM needs, a private /run for sudo's records,
                // and a host name that resolves, as the guest's does.
                // A BTEST_UNPRIVILEGED case runs as an ordinary account, as btest
                // runs it, without them.
                let unprivileged =
                    case.is_some_and(|c| c.env.get("BTEST_UNPRIVILEGED").is_some_and(|v| v == "1"));
                if matches!(
                    self.name(),
                    "su" | "runuser" | "sudo" | "visudo" | "login" | "sulogin"
                ) && case.is_some_and(|c| c.env.get("BTEST_ROOT").is_some_and(|v| v == "1"))
                    && !unprivileged
                {
                    cmd.args([
                        "--cap-add=SETUID",
                        "--cap-add=SETGID",
                        "--cap-add=AUDIT_WRITE",
                        "--tmpfs=/run:mode=0755,size=1m",
                        "--hostname=localhost",
                    ]);
                }
                // ISC cron creates its validation temporary even for -n.
                if path == "/usr/bin/crontab" {
                    cmd.arg("--tmpfs=/var/spool/cron:mode=0700,size=2m");
                    cmd.arg("--tmpfs=/var/spool/cron/crontabs:mode=0700,size=2m");
                }
                let mut mount = |src: &Path, dst: &str| {
                    cmd.arg("--mount").arg(format!(
                        "type=bind,src={},dst={dst},readonly",
                        src.display()
                    ));
                };
                // lastlog -R requires chroot. Keep the capability set empty
                // and supply the two databases at the container's root.
                if path == "/opt/records/lastlog" && scratch.join("var/log/lastlog").exists() {
                    for db in ["etc/passwd", "var/log/lastlog"] {
                        let file = scratch.join(db).canonicalize()?;
                        if !file.starts_with(scratch.canonicalize()?) || !file.is_file() {
                            return Err("invalid lastlog database fixture".into());
                        }
                        mount(&file, &format!("/{db}"));
                    }
                }
                // btest runs a BTEST_ACCOUNTS case in its own directory as the
                // root directory. The reference reads the same three account
                // files from the fixture in place of the image's.
                let fixture = matches!(self.name(), "expiry" | "lslogins")
                    && case.is_some_and(|c| accounts::fixture_root(&c.argv));
                if fixture
                    || case.is_some_and(|c| c.env.get("BTEST_ACCOUNTS").is_some_and(|v| v == "1"))
                {
                    for file_name in ["etc/passwd", "etc/group", "etc/shadow"] {
                        let db = if fixture {
                            format!("db/{file_name}")
                        } else {
                            file_name.to_owned()
                        };
                        let file = scratch.join(db).canonicalize()?;
                        if !file.starts_with(scratch.canonicalize()?) || !file.is_file() {
                            return Err("invalid account fixture".into());
                        }
                        mount(&file, &format!("/{file_name}"));
                    }
                }
                if account_root {
                    let driver = scratch.with_file_name("account-root.sh");
                    fs::write(&driver, include_bytes!("account-root.sh"))?;
                    mount(&driver, "/account-root.sh");
                }
                if process {
                    let driver = scratch.with_file_name("process.pl");
                    fs::write(&driver, include_bytes!("process.pl"))?;
                    mount(&driver, "/process.pl");
                }
                let tree = case.is_some_and(|c| !c.tree.is_empty());
                if tree {
                    let (driver, manifest) = support
                        .and_then(|s| s.tree.as_ref())
                        .ok_or("missing tree driver")?;
                    mount(driver, "/tree");
                    mount(manifest, "/manifest.json");
                }
                let encoder = format!("/encoder/{}", self.name());
                let path = if case.is_some_and(|c| c.cross_decode) {
                    mount(
                        support
                            .and_then(|s| s.encoder.as_deref())
                            .ok_or("missing encoder")?,
                        &encoder,
                    );
                    encoder.as_str()
                } else {
                    path.as_str()
                };
                // mandb(8) as root tries to change ownership of the manpath.
                // Use the unprivileged UID/GID from Debian Policy §9.2.2.
                // locate and sendmail drop group privileges when invoked as root.
                // chown's --from filter needs an unprivileged fixture owner.
                if path == "/usr/bin/chown"
                    || (path == "/usr/bin/man" && scratch.join("whatis").is_file())
                    || matches!(path, "/usr/bin/locate" | "/usr/sbin/sendmail")
                    || unprivileged
                {
                    cmd.args(["--user", "65534:65534"]);
                }
                let peer = case.filter(|c| c.env.contains_key("LOOPBACK_PEER"));
                if peer.is_some() {
                    let driver = std::env::var_os("BCAPTURE_PEER")
                        .ok_or("set BCAPTURE_PEER to the Linux peer driver")?;
                    cmd.arg("--mount").arg(format!(
                        "type=bind,src={},dst=/peer,readonly",
                        Path::new(&driver).canonicalize()?.display()
                    ));
                }
                let script = case.and_then(|c| c.script.as_ref());
                if script.is_some() {
                    if !matches!(self, Self::Linux { .. }) {
                        return Err("terminal steps require --linux".into());
                    }
                    let driver = std::env::var_os("BCAPTURE_PTY")
                        .ok_or("set BCAPTURE_PTY to the Linux terminal driver (see README)")?;
                    cmd.arg("--mount").arg(format!(
                        "type=bind,src={},dst=/pty,readonly",
                        Path::new(&driver).canonicalize()?.display()
                    ));
                }
                if matches!(case.map(|c| c.stdout), Some(Stdout::Prefix(_))) {
                    let driver = scratch.with_file_name("prefix.pl");
                    fs::write(&driver, include_bytes!("prefix.pl"))?;
                    cmd.arg("--mount").arg(format!(
                        "type=bind,src={},dst=/prefix.pl,readonly",
                        driver.display()
                    ));
                }
                cmd.arg("--mount")
                    .arg(format!(
                        "type=bind,src={},dst=/fixture,readonly",
                        scratch.display()
                    ))
                    .args([
                        "-w",
                        "/work",
                        self.image(),
                        "/bin/sh",
                        "-c",
                        include_str!("debian.sh"),
                        path,
                    ])
                    .args(env);
                for (key, value) in native {
                    cmd.arg("--bcapture-env")
                        .arg(format!("{key}={}", octal(value.as_encoded_bytes())));
                }
                if let Some(case) = case {
                    // The wrapper reopens stdout read-only, as btest and
                    // breplay do, so the reference's writes fail with EBADF.
                    if matches!(case.stdout, Stdout::Closed) {
                        if script.is_some() {
                            return Err("closed stdout requires direct pipes".into());
                        }
                        cmd.arg("--bcapture-closed");
                    }
                    if let Some(peer) = peer {
                        cmd.arg("/peer").arg(self.name()).arg(&peer.id);
                    }
                    if let Some(script) = script {
                        cmd.arg("/pty")
                            .arg(case.timeout.as_millis().to_string())
                            .arg(&script.json);
                    } else {
                        cmd.args(["/usr/bin/timeout", "-s", "KILL"])
                            .arg(format!("{}s", case.timeout.as_secs_f64()));
                        if process {
                            cmd.args(["/usr/bin/perl", "/process.pl"]);
                        }
                        if let Stdout::Prefix(n) = case.stdout {
                            cmd.args(["/usr/bin/perl", "/prefix.pl"]).arg(n.to_string());
                        }
                        if tree {
                            cmd.arg("/tree").arg(&case.id);
                        }
                    }
                }
                if case.is_some() {
                    if account_root {
                        cmd.args(["/bin/sh", "/account-root.sh"]);
                    }
                    cmd.arg(path).arg("--bcapture-args");
                } else {
                    cmd.arg(path);
                }
                Ok(cmd)
            }
        }
    }

    fn version(&self) -> Result<String> {
        if let Self::Linux { image, version, .. } = self {
            return Ok(format!("{image} {}\t{version}", self.name()));
        }
        let scratch = tempdir()?;
        let ncurses = matches!(self.name(), "clear" | "reset" | "tput" | "tset");
        // test treats --version as an expression. Its companion [ in the
        // same coreutils installation reports the release.
        let companion;
        let reporter = if matches!(self.name(), "test" | "gtest") {
            companion = Self::new("bracket", matches!(self, Self::Debian(_)))?;
            &companion
        } else {
            self
        };
        let output = reporter
            .command(&scratch_tree(scratch.path())?, None, None)?
            .arg(if ncurses {
                "-V"
            } else if self.name() == "xxd" {
                "-v"
            } else {
                "--version"
            })
            .output()?;
        let banner = std::str::from_utf8(
            if matches!(self.name(), "xxd" | "dos2unix" | "unix2dos") && output.stdout.is_empty() {
                &output.stderr
            } else {
                &output.stdout
            },
        )?;
        let version = banner.lines().next().unwrap_or("");
        let dd_prefix = "dd (coreutils) ";
        let verified = if matches!(self.name(), "cal" | "hexdump" | "hd" | "getopt") {
            version.contains("util-linux")
        } else if matches!(self.name(), "dos2unix" | "unix2dos" | "xxd") {
            version.starts_with(&format!("{} ", self.name()))
        } else if ncurses {
            version.starts_with("ncurses ")
        } else if matches!(self.name(), "bc" | "dc") {
            version.starts_with(&format!("{} ", self.name()))
                && banner.contains("Free Software Foundation")
        } else if matches!(self, Self::Debian(_)) && matches!(self.name(), "column" | "rev") {
            version.starts_with(&format!("{} from util-linux ", self.name()))
        } else if self.name() == "getconf" {
            version.starts_with("getconf (Debian GLIBC ")
                || version.starts_with("getconf (GNU libc) ")
        } else if self.name() == "tree" {
            version.starts_with("tree v")
        } else if matches!(self.name(), "dd" | "gdd") && version.starts_with(dd_prefix) {
            // Some dd releases omit the vendor. Require the exact release
            // reported by GNU cp alongside this executable.
            let cp = match self {
                Self::Brew(path) => Self::Brew(path.with_file_name("gcp")),
                Self::Debian(_) | Self::Linux { .. } => Self::Debian("/usr/bin/cp".into()),
            };
            cp.version()?.ends_with(&format!(
                "cp (GNU coreutils) {}",
                &version[dd_prefix.len()..]
            ))
        } else {
            version.contains("GNU")
        };
        // GNU false returns failure even when printing its version.
        let expected = i32::from(matches!(self.name(), "false" | "gfalse"));
        if output.status.code() != Some(expected)
            || !verified
            || !version.bytes().any(|b| b.is_ascii_digit())
        {
            return Err(format!(
                "cannot verify {} {} ({}, {version:?}): {}",
                if ncurses { "ncurses" } else { "GNU" },
                self.name(),
                output.status,
                String::from_utf8_lossy(&output.stderr)
            )
            .into());
        }
        let source = match self {
            Self::Brew(_) => "Homebrew",
            Self::Debian(_) | Self::Linux { .. } => self.image(),
        };
        Ok(format!("{source} {}\t{version}", self.name()))
    }
}

fn scratch_tree(parent: &Path) -> io::Result<PathBuf> {
    let work = parent.join("work");
    fs::create_dir(&work)?;
    fs::create_dir(parent.join("tmp"))?;
    work.canonicalize()
}

fn drain(reader: impl Read, limit: usize) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    reader.take(limit as u64).read_to_end(&mut bytes)?;
    if bytes.len() > MAX_OUTPUT {
        return Err(io::Error::other("output exceeds 1 MiB"));
    }
    Ok(bytes)
}

fn octal(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut word = String::new();
    for byte in bytes {
        write!(word, "\\{byte:03o}").unwrap();
    }
    word
}

// APFS rejects non-UTF-8 directory entries. Stage regular files under
// temporary names and rename them only inside the disposable tmpfs.
fn stage_fixture(spec: &str, root: &Path, debian: bool) -> Result<Vec<(String, String)>> {
    use bu_case::json::Json;
    let original = Fixture::parse(spec)?;
    let mut moves = Vec::new();
    if debian {
        let mut json = Json::parse(spec)?;
        let Json::Object(fields) = &mut json else {
            unreachable!()
        };
        let Some(Json::Array(entries)) = fields.get_mut("entries") else {
            unreachable!()
        };
        for (index, entry) in entries.iter_mut().enumerate() {
            let Json::Object(fields) = entry else {
                unreachable!()
            };
            let Some(Json::Object(path)) = fields.get("path") else {
                continue;
            };
            let Some(Json::String(hex)) = path.get("hex") else {
                unreachable!()
            };
            // Fixture::parse has already validated the hex, the relative
            // components, uniqueness, and every parent directory.
            let bytes = (0..hex.len())
                .step_by(2)
                .map(|i| u8::from_str_radix(&hex[i..i + 2], 16))
                .collect::<std::result::Result<Vec<_>, _>>()?;
            if std::str::from_utf8(&bytes).is_ok() {
                continue;
            }
            if !matches!(fields.get("kind"),Some(Json::String(k)) if k=="file") {
                return Err("Debian native fixture names require regular files".into());
            }
            let temp = format!(".bcapture-file-{index}");
            fields.insert("path".into(), Json::String(temp.clone()));
            moves.push((temp, octal(&bytes)));
        }
        if !moves.is_empty() {
            Fixture::parse(&json.to_string())?.materialize(root)?;
            return Ok(moves);
        }
    }
    original.materialize(root)?;
    Ok(moves)
}

fn capture(
    suite: &Path,
    oracle: &Oracle,
    case: &Case,
    support: Option<&Support>,
) -> Result<Goldens> {
    if oracle.name() == "gfind"
        && case.argv.iter().any(|arg| {
            matches!(
                arg.to_str().unwrap_or_default(),
                "-exec" | "-execdir" | "-ok" | "-okdir"
            )
        })
    {
        return Err("find actions requiring subprocesses need --debian".into());
    }
    if case.argv.iter().any(|arg| {
        matches!(
            arg.to_str().unwrap_or_default(),
            "--help" | "--hel" | "--he" | "--h" | "-help"
        ) || (oracle.name() == "gawk" && arg == "-h")
    }) {
        return Err("write help cases manually".into());
    }
    let tmp = tempdir()?;
    let root = scratch_tree(tmp.path())?;
    let mut moves = Vec::new();
    if let Some(name) = &case.fixture {
        let spec = fs::read_to_string(suite.join("fixtures").join(format!("{name}.json")))?;
        moves = stage_fixture(&spec, &root, !matches!(oracle, Oracle::Brew(_)))?;
    }
    let input = suite.join("inputs").join(format!("{}.in", case.input_id()));
    let stdin = if let Some(spec) = &case.fuzz {
        use std::io::Seek;
        let mut file = tempfile::tempfile()?;
        file.write_all(&spec.input(&input)?)?;
        file.rewind()?;
        Stdio::from(file)
    } else {
        match File::open(input) {
            Ok(file) => Stdio::from(file),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Stdio::null(),
            Err(e) => return Err(e.into()),
        }
    };
    let stdout = match case.stdout {
        Stdout::Closed => Stdio::from(io::pipe()?.0),
        _ => Stdio::piped(),
    };
    let mut cmd = oracle.command(&root, Some(case), support)?;
    let (container_args, prefixes) = match oracle {
        Oracle::Brew(_) => (case.argv.clone(), Vec::new()),
        _ => accounts::absolute_prefix(oracle.name(), &case.argv),
    };
    match oracle {
        Oracle::Brew(_) => {
            cmd.args(&case.argv);
        }
        Oracle::Debian(_) | Oracle::Linux { .. } => {
            for (src, dst) in moves {
                cmd.arg("m").arg(src).arg(dst);
            }
            cmd.arg("a");
            if case.script.is_some() {
                cmd.arg(
                    if suite
                        .join("inputs")
                        .join(format!("{}.in", case.id))
                        .try_exists()?
                    {
                        "spipe"
                    } else {
                        "stty"
                    },
                );
            }
            if oracle.name() == "bash" {
                // bash(1): follow POSIX where the default behavior differs.
                cmd.arg("s--posix");
            }
            // Docker serializes argv as JSON. Encode malformed arguments
            // before crossing that boundary. The wrapper restores each word.
            // Inetutils ping is IPv4-only, and traceroute prints numeric
            // addresses by default. The board also asks for Linux's explicit
            // spellings. Replay passes them through to our commands.
            let mut args = container_args.as_slice();
            if case.env.contains_key("LOOPBACK_PEER")
                && matches!(
                    (
                        oracle.name(),
                        case.id.as_str(),
                        args.first().and_then(|a| a.to_str())
                    ),
                    ("ping", "small", Some("-4")) | ("traceroute", "gateway", Some("-n"))
                )
            {
                args = &args[1..];
            }
            for arg in args {
                if let Some(text) = arg.to_str() {
                    cmd.arg(format!("s{text}"));
                } else {
                    cmd.arg(format!("b{}", octal(arg.as_encoded_bytes())));
                }
            }
        }
    }
    let mut child = cmd
        .stdin(stdin)
        .stdout(stdout)
        .stderr(Stdio::piped())
        .spawn()?;
    let limit = match case.stdout {
        Stdout::Prefix(n) => n,
        _ => MAX_OUTPUT + 1,
    };
    let stdout = child.stdout.take();
    let stderr = child.stderr.take().unwrap();
    // Drop the prefix pipe immediately after the requested bytes, before waiting for SIGPIPE.
    let tree = !case.tree.is_empty();
    let out = thread::spawn(move || {
        stdout.map_or(Ok(Vec::new()), |r| {
            if !tree {
                return drain(r, limit);
            }
            let mut bytes = Vec::new();
            r.take((2 * MAX_OUTPUT + 9) as u64)
                .read_to_end(&mut bytes)?;
            Ok(bytes)
        })
    });
    let err = thread::spawn(move || drain(stderr, MAX_OUTPUT + 1));
    let status = match oracle {
        Oracle::Brew(_) => match child.wait_timeout(case.timeout)? {
            Some(status) => status,
            None => {
                child.kill()?;
                child.wait()?;
                return Err("oracle timed out".into());
            }
        },
        Oracle::Debian(_) | Oracle::Linux { .. } => child.wait()?,
    };
    let mut out = out.join().unwrap()?;
    let mut raw = err.join().unwrap()?;
    accounts::restore(&mut raw, &prefixes);
    let tree = if tree {
        let end = out.len().checked_sub(8).ok_or("missing tree frame")?;
        let size = u64::from_le_bytes(out[end..].try_into()?) as usize;
        let start = end.checked_sub(size).ok_or("invalid tree frame")?;
        if size > MAX_OUTPUT || start > MAX_OUTPUT {
            return Err("output or tree exceeds 1 MiB".into());
        }
        out.truncate(end);
        Some(out.split_off(start))
    } else {
        None
    };
    accounts::restore(&mut out, &prefixes);
    let diagnostic = String::from_utf8_lossy(&raw);
    if diagnostic.contains("Operation not permitted")
        || diagnostic.contains("Read-only file system")
        || diagnostic.contains("failed to run command")
    {
        return Err(format!("possible sandbox restriction: {diagnostic}").into());
    }
    if [&out, &raw].iter().any(|stream| {
        stream
            .split(|&b| b == b'\n')
            .any(|line| line.starts_with(b"Usage: ") || line.starts_with(b"usage: "))
    }) {
        return Err("usage text must be written manually".into());
    }
    let sigpipe = !matches!(oracle, Oracle::Brew(_))
        && matches!(case.stdout, Stdout::Prefix(_))
        && status.code() == Some(141);
    if !matches!(oracle, Oracle::Brew(_)) && !sigpipe && !matches!(status.code(), Some(0..=123)) {
        return Err(format!(
            "container or command failed ({status}): {}",
            String::from_utf8_lossy(&raw)
        )
        .into());
    }
    let status = if sigpipe {
        "signal:13".to_owned()
    } else if case.script.is_some() {
        let end = out
            .iter()
            .position(|&b| b == b'\n')
            .ok_or("missing PTY status")?;
        let record = std::str::from_utf8(&out[..end])?
            .strip_prefix("status ")
            .ok_or("invalid PTY status")?
            .to_owned();
        out.drain(..=end);
        record
    } else {
        match status.code() {
            Some(code) => code.to_string(),
            None => format!("signal:{}", status.signal().ok_or("unknown status")?),
        }
    };
    let err = bu_case::normalize_stderr(&raw, Path::new(oracle.path()));
    if let Some(spec) = &case.fuzz {
        if status != spec.status.to_string() {
            return Err(format!("expected fuzz status {}, got {status}", spec.status).into());
        }
    }
    Ok(Goldens {
        out,
        err,
        status,
        tree,
    })
}

mod revisions;
fn run() -> Result<()> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if let [linux, battery, dir] = args.as_slice() {
        if linux == "--linux" && battery == "--battery" {
            return battery::capture(Path::new(dir));
        }
    }
    let (flag, decoder, dir) = match args.as_slice() {
        [dir] => (None, None, dir),
        [flag, dir] if flag == "--debian" || flag == "--linux" => (flag.to_str(), None, dir),
        [linux, cross, decoder, dir] if linux == "--linux" && cross == "--cross-decode" => (
            Some("--linux"),
            Some(decoder.to_str().ok_or("invalid decoder name")?),
            dir,
        ),
        _ => {
            return Err(
                "usage: bcapture [--linux [--cross-decode DECODER]|--debian] SUITE_DIR\n       bcapture --linux --battery BATTERY_DIR".into(),
            )
        }
    };
    let dir = Path::new(dir);
    let mut suite = Suite::parse(&fs::read_to_string(dir.join("manifest.json"))?)?;
    if !suite.cases.iter().any(|c| c.source == "gnu") {
        return Err("suite has no GNU cases".into());
    }
    let debian = flag == Some("--debian");
    // Keep recaptures of pinned suites on Linux even when the caller
    // omits the backend flag. Standalone backend probes have no record.
    let record = dir.join("golden/ORACLE");
    let previous = if record.try_exists()? {
        fs::read_to_string(&record)?
    } else {
        String::new()
    };
    let coreutils = previous.contains("\tcoreutils ");
    // A manual case's record names the reference command line and why
    // bcapture cannot run it. Recaptures keep those rows.
    let mut manual: std::collections::HashMap<&str, &str> = previous
        .lines()
        .filter_map(|row| Some((row.split_once('\t')?.0, row)))
        .collect();
    let oracle = if flag == Some("--linux") || coreutils {
        Oracle::linux(&suite.binary)?
    } else {
        Oracle::new(&suite.binary, debian)?
    };
    let version = oracle.version()?;
    if version.contains("coreutils)")
        && dir
            .canonicalize()?
            .ancestors()
            .any(|p| p.join("COREUTILS-REFERENCE").is_file())
    {
        return Err("capture coreutils suites with --linux".into());
    }
    let support = Support::new(dir, &suite, &oracle, decoder)?;
    let golden = dir.join("golden");
    if !golden.exists() {
        fs::create_dir(&golden)?;
    }
    if !golden.symlink_metadata()?.is_dir() {
        return Err("expected a golden directory".into());
    }
    let mut staged = Vec::new();
    let mut stage = |name: String, bytes: &[u8]| -> Result<()> {
        let mut file = NamedTempFile::new_in(&golden)?;
        file.write_all(bytes)?;
        staged.push((file, golden.join(name)));
        Ok(())
    };
    let mut captured = std::collections::HashMap::new();
    let mut batch = if debian
        && suite.binary == "diff"
        && std::env::var_os("BCAPTURE_DIFF_HISTORY").is_some()
    {
        let cases: Vec<_> = suite.cases.iter().filter(|c| c.source == "gnu").collect();
        Some(revisions::capture(dir, &cases)?.into_iter())
    } else {
        None
    };
    for case in suite.cases.iter_mut().filter(|c| c.source == "gnu") {
        let id = &case.id;
        // Compression admits multiple encodings. Keep the workspace bytes
        // only after the reference has recovered the entire fixture.
        if cross::compressed_member(case, &suite.binary) {
            case.cross_decode = true;
        }
        let result = if let Some(results) = &mut batch {
            results.next().ok_or("missing revision")?
        } else {
            capture(dir, &oracle, case, support.as_ref()).map_err(|e| format!("{id}: {e}"))?
        };
        let archive = cross::archive_member(case, &suite.binary);
        if archive {
            // Preserve the reference bytes as the golden. Require both exact
            // encoding and independent recovery of the fixture contents.
            case.cross_decode = true;
            let ours = capture(dir, &oracle, case, support.as_ref())?;
            if ours.status != "0" || ours.out != result.out {
                return Err(format!(
                    "{id}: archive differs from reference at byte {:?}, status {}",
                    ours.out.iter().zip(&result.out).position(|(a, b)| a != b),
                    ours.status
                )
                .into());
            }
        }
        let provenance = if case.cross_decode {
            if result.status != "0" {
                return Err(format!("{id}: encoder failed with status {}", result.status).into());
            }
            support.as_ref().ok_or("missing cross decoder")?.verify(
                dir,
                case,
                &result.out,
                &suite.binary,
            )?
        } else {
            version.clone()
        };
        if let Some(bytes) = &result.tree {
            stage(format!("{id}.tree"), bytes)?;
        } else if !case.tree.is_empty() {
            return Err(format!("{id}: missing output tree").into());
        }
        let mut stdout = result.out;
        if suite.binary == "ldd" && id == "versions" {
            // Static inspection has no runtime load addresses. Preserve the
            // complete dependency list and version block, including paths.
            let mut report = Vec::new();
            for line in stdout.split_inclusive(|&b| b == b'\n') {
                if let Some((prefix, address)) = line.split_last_chunk::<22>() {
                    if address.starts_with(b" (0x")
                        && address[4..20].iter().all(u8::is_ascii_hexdigit)
                        && address.ends_with(b")\n")
                    {
                        report.extend_from_slice(prefix);
                        report.push(b'\n');
                        continue;
                    }
                }
                report.extend_from_slice(line);
            }
            stdout = report;
        }
        if case.env.contains_key("LOOPBACK_PEER") {
            for (key, address) in [
                ("{loopback}", std::net::Ipv4Addr::LOCALHOST),
                ("{wildcard}", std::net::Ipv4Addr::UNSPECIFIED),
            ] {
                let value = address.to_string();
                while let Some(i) = stdout
                    .windows(value.len())
                    .position(|s| s == value.as_bytes())
                {
                    stdout.splice(i..i + value.len(), key.bytes());
                }
            }
        }
        stage(format!("{id}.out"), &stdout)?;
        stage(format!("{id}.err"), &result.err)?;
        stage(
            format!("{id}.status"),
            format!("{}\n", result.status).as_bytes(),
        )?;
        captured.insert(id.clone(), format!("{id}\t{provenance}\n"));
    }
    let mut records = String::new();
    for case in &suite.cases {
        if let Some(row) = captured.remove(&case.id) {
            records.push_str(&row);
        } else if let Some(row) = manual.remove(case.id.as_str()) {
            if case.source == "manual" {
                records.push_str(row);
                records.push('\n');
            }
        }
    }
    stage("ORACLE".into(), records.as_bytes())?;
    for (file, path) in staged {
        file.persist(path)?;
    }
    Ok(())
}

fn main() {
    if let Err(error) = run() {
        eprintln!("bcapture: {error}");
        std::process::exit(1);
    }
}
