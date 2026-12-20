//! The benchmark executable and the low-level operations it measures.
mod attr_work;
pub mod bench;
mod bench_dir;
mod io_work;
mod process_work;

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs::{self, File};
use std::hint::black_box;
use std::io::{self, Read, Write};
use std::path::Path;
use std::process::{Command, ExitCode, Stdio};
use std::rc::Rc;
use std::time::Instant;

type Metrics = BTreeMap<&'static str, u64>;

const MIB: usize = 1024 * 1024;
const PROBE_VERSION: u32 = 6;

/// /proc/stat as it read just before and just after each named phase of a
/// workload, so each phase's CPU over the guest's vCPUs is known on both systems,
/// including work the kernel does on other CPUs meanwhile.
#[derive(Default)]
pub struct Phases(Vec<(&'static str, Rc<String>, Rc<String>)>);

struct PhaseMark(Instant, Rc<String>);

impl Phases {
    pub fn run<T>(
        &mut self,
        name: &'static str,
        work: impl FnOnce() -> io::Result<T>,
    ) -> io::Result<T> {
        let mut mark = Self::mark();
        let result = work();
        self.advance(name, &mut mark);
        result
    }

    fn cpu_snapshot() -> Rc<String> {
        Rc::new(read_counter("/proc/stat").unwrap_or_default())
    }

    fn mark() -> PhaseMark {
        let cpu = Self::cpu_snapshot();
        PhaseMark(Instant::now(), cpu)
    }

    // Adjacent phases share one boundary snapshot and one timestamp.
    fn advance(&mut self, name: &'static str, mark: &mut PhaseMark) -> u64 {
        let end = Instant::now();
        let elapsed = end.duration_since(mark.0).as_nanos() as u64;
        let after = Self::cpu_snapshot();
        self.0.push((name, Rc::clone(&mark.1), Rc::clone(&after)));
        *mark = PhaseMark(end, after);
        elapsed
    }

    fn json(&self) -> String {
        let fields = self
            .0
            .iter()
            .map(|(name, before, after)| {
                format!(
                    "{}:{{\"before\":{},\"after\":{}}}",
                    json_string(name),
                    json_string(before),
                    json_string(after)
                )
            })
            .collect::<Vec<_>>();
        format!("{{{}}}", fields.join(","))
    }
}

fn ns(start: Instant) -> u64 {
    start.elapsed().as_nanos() as u64
}

fn json_string(value: &str) -> String {
    use std::fmt::Write;
    let mut quoted = String::from("\"");
    for ch in value.chars() {
        match ch {
            '"' => quoted.push_str("\\\""),
            '\\' => quoted.push_str("\\\\"),
            ch if ch <= '\u{1f}' => write!(&mut quoted, "\\u{:04x}", ch as u32).unwrap(),
            ch => quoted.push(ch),
        }
    }
    quoted.push('"');
    quoted
}

// Keep the receipt key stable for old kernels and Linux.
fn read_counter(path: &str) -> io::Result<String> {
    if path == "/proc/stat" {
        match fs::read_to_string("/proc/breenix/stat") {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            result => return result,
        }
    }
    fs::read_to_string(path)
}

fn counters() -> BTreeMap<&'static str, String> {
    [
        "/proc/stat",
        "/proc/interrupts",
        "/proc/self/stat",
        "/proc/meminfo",
        "/proc/cowinfo",
        "/proc/block/cache",
        "/proc/trace/rx_counters",
        "/proc/uptime",
        "/proc/net/snmp",
        "/proc/net/netstat",
        "/proc/net/tcp_stats",
        // Linux: the device's requests, sectors and flushes; system-wide page faults.
        "/proc/diskstats",
        "/proc/vmstat",
    ]
    .into_iter()
    .filter_map(|path| read_counter(path).ok().map(|value| (path, value)))
    .collect()
}

fn object<T>(map: &BTreeMap<&str, T>, encode: impl Fn(&T) -> String) -> String {
    let fields = map
        .iter()
        .map(|(key, value)| format!("{}:{}", json_string(key), encode(value)))
        .collect::<Vec<_>>();
    format!("{{{}}}", fields.join(","))
}

fn command(args: &[String], metrics: &mut Metrics) -> io::Result<()> {
    let [cwd, executable, args @ ..] = args else {
        return Err(invalid("command CWD EXECUTABLE [ARG ...]"));
    };
    let start = Instant::now();
    let mut child = Command::new(executable)
        .args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()?;
    let mut stdout = child.stdout.take().expect("piped stdout");
    let mut byte = [0; 1];
    let read = stdout.read(&mut byte);
    if matches!(read, Ok(1)) {
        metrics.insert("first_output_ns", ns(start));
    }
    let tail = io::copy(&mut stdout, &mut io::sink());
    drop(stdout);
    let status = child.wait()?;
    metrics.insert("stdout_bytes", read? as u64 + tail?);
    if !status.success() {
        return Err(io::Error::other(status.to_string()));
    }
    Ok(())
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

fn count(value: &str, max: usize) -> io::Result<usize> {
    value
        .parse::<usize>()
        .ok()
        .filter(|value| (1..=max).contains(value))
        .ok_or_else(|| invalid("count outside allowed range"))
}

fn workload(
    dir: &Path,
    args: &[String],
    metrics: &mut Metrics,
    phases: &mut Phases,
) -> io::Result<()> {
    let words = args.iter().map(String::as_str).collect::<Vec<_>>();
    match words.as_slice() {
        ["command", ..] => command(&args[1..], metrics),
        ["fork-exec", binary, loops] => {
            let loops = count(loops, 10_000)?;
            if !Path::new(binary).is_absolute() {
                return Err(invalid("fork-exec expects an absolute executable path"));
            }
            process_work::fork_exec(Path::new(binary), loops, metrics, phases)
        }
        // Ascending first touch, which fault-ahead policies batch, and descending,
        // which no fault lands just past the previous one and so takes a fault per page.
        ["anonymous", order @ ..] => {
            let descending = match order {
                [] => false,
                ["descending"] => true,
                _ => return Err(invalid("anonymous [descending]")),
            };
            let size = 256 * MIB;
            let page = bench::page_size();
            bench::touch_anonymous(size, page, descending)?;
            metrics.extend([
                ("descending", u64::from(descending)),
                ("bytes", size as u64),
                ("pages_touched", (size / page) as u64),
                ("page_bytes", page as u64),
            ]);
            Ok(())
        }
        ["file-map", path] => {
            let file = File::open(path)?;
            let len = file.metadata()?.len() as usize;
            let start = Instant::now();
            let mapping = bench::Mapping::new(len, Some(&file))?;
            metrics.insert("map_ns", ns(start));
            let start = Instant::now();
            let stride = 4096;
            metrics.insert("checksum", mapping.touch_read(stride));
            metrics.insert("touch_ns", ns(start));
            // The row ends when the mapping is released, not when the last load lands.
            let start = Instant::now();
            drop(mapping);
            metrics.insert("unmap_ns", ns(start));
            metrics.extend([
                ("bytes", len as u64),
                ("stride_bytes", stride as u64),
                ("page_bytes", bench::page_size() as u64),
            ]);
            Ok(())
        }
        ["copy-bytes"] => {
            let mut source = vec![0x55u8; 128 * MIB];
            let mut target = vec![0xaau8; source.len()];
            black_box(&mut source);
            black_box(&mut target);
            let start = Instant::now();
            for _ in 0..8 {
                target.copy_from_slice(black_box(&source));
                black_box(&mut target);
            }
            metrics.extend([
                ("copy_ns", ns(start)),
                ("bytes_copied", (source.len() * 8) as u64),
            ]);
            Ok(())
        }
        ["sequential", bytes] => io_work::sequential(dir, count(bytes, 1024 * MIB)?, metrics),
        ["small-files", files] => io_work::small_files(dir, count(files, 10_000)?, metrics, phases),
        ["walk", files] => io_work::walk(dir, count(files, 10_000)?, metrics, phases),
        ["fsync", calls] => io_work::sync_latency(dir, count(calls, 1000)?, metrics),
        ["getpid", loops] => attr_work::getpid(count(loops, 100_000_000)?, metrics),
        ["malloc", threads, loops] => {
            attr_work::malloc(count(threads, 64)?, count(loops, 100_000_000)?, metrics)
        }
        ["tcp", direction, address, bytes] => {
            attr_work::tcp(direction, address, count(bytes, 1024 * MIB)?, metrics)
        }
        ["aes-gcm", bytes] => attr_work::aes_gcm(count(bytes, 1024 * MIB)?, metrics),
        ["hmac-sha256", bytes] => attr_work::hmac_sha256(count(bytes, 1024 * MIB)?, metrics),
        ["fixture", path, bytes] => attr_work::fixture(path, count(bytes, 1024 * MIB)?),
        _ => Err(invalid("unknown workload or argument count")),
    }
}

fn run(args: &[String]) -> io::Result<bool> {
    let [data, reports, sample, workload_args @ ..] = args else {
        return Err(invalid(
            "usage: bbench DATA_DIR REPORT_DIR SAMPLE WORKLOAD [ARG ...]",
        ));
    };
    if sample.is_empty()
        || !sample
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    {
        return Err(invalid(
            "sample must contain only ASCII letters, digits or hyphens",
        ));
    }
    let reports = Path::new(reports);
    let destination = reports.join(format!("{sample}.json"));
    let partial = destination.with_extension("partial");
    if destination.try_exists()? || partial.try_exists()? {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "sample already exists",
        ));
    }
    let dir = Path::new(data).join(sample);
    fs::create_dir(&dir)?;
    let before = counters();
    let start = Instant::now();
    let mut metrics = Metrics::new();
    let mut phases = Phases::default();
    let result = workload(&dir, workload_args, &mut metrics, &mut phases);
    let wall = ns(start);
    let after = counters();
    let cleanup = fs::remove_dir_all(dir);
    let result = result.and(cleanup);
    let error = result
        .as_ref()
        .err()
        .map_or("null".into(), |err| json_string(&err.to_string()));
    let argv = workload_args
        .iter()
        .map(|arg| json_string(arg))
        .collect::<Vec<_>>();
    let report = format!(
        "{{\"sample\":{},\"argv\":[{}],\"probe_version\":{PROBE_VERSION},\"wall_ns\":{wall},\"metrics\":{},\"error\":{error},\"before\":{},\"after\":{},\"phases\":{}}}\n",
        json_string(sample), argv.join(","), object(&metrics, u64::to_string),
        object(&before, |s| json_string(s)), object(&after, |s| json_string(s)),
        phases.json(),
    );
    let mut file = File::options()
        .create_new(true)
        .write(true)
        .open(&partial)?;
    file.write_all(report.as_bytes())?;
    file.sync_all()?;
    // Publish without replacing a completed run, even if a sample ID is reused.
    if destination.try_exists()? {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "sample already exists",
        ));
    }
    fs::rename(partial, destination)?;
    File::open(reports)?.sync_all()?;
    io::stdout().lock().write_all(report.as_bytes())?;
    Ok(result.is_ok())
}

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let Ok(args) = argv
        .skip(1)
        .map(OsString::into_string)
        .collect::<Result<Vec<_>, _>>()
    else {
        eprintln!("bbench: arguments must be UTF-8");
        return ExitCode::FAILURE;
    };
    if args == ["--version"] {
        return match bu_diag::print_version("bbench", env!("CARGO_PKG_VERSION")) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("bbench: {error}");
                ExitCode::FAILURE
            }
        };
    }
    match run(&args) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(error) => {
            eprintln!("bbench: {error}");
            ExitCode::FAILURE
        }
    }
}
