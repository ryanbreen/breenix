//! proc_stat(5). A filtered metal watch accepts one selector. Use the
//! setup hook for the three-minute interval, keeping the normal child
//! deadline for the checks. A full run measures across preceding cases.
use super::{check, proc_maps_case, system_cases, time, CaseResult};
use breenix_suite::suite::case_diagnostic;
use std::sync::OnceLock;

struct Sample {
    ns: i128,
    columns: [u64; 10],
    cpus: usize,
}

fn sample() -> Result<Sample, String> {
    let now = || {
        time::now_monotonic()
            .map(|t| t.as_nanos())
            .map_err(|e| e.to_string())
    };
    let start = now()?;
    let stat = std::fs::read_to_string("/proc/stat").map_err(|e| e.to_string())?;
    let end = now()?;
    let mut rows = stat.lines().take_while(|row| row.starts_with("cpu"));
    let parse = |row: &str| -> Result<[u64; 10], String> {
        row.split_whitespace()
            .skip(1)
            .map(|word| word.parse().map_err(|_| row.to_string()))
            .collect::<Result<Vec<u64>, _>>()?
            .try_into()
            .map_err(|_| row.to_string())
    };
    let columns = parse(rows.next().ok_or("missing cpu")?)?;
    let mut sum = [0u64; 10];
    let mut cpus = 0;
    for row in rows {
        for (total, n) in sum.iter_mut().zip(parse(row)?) {
            *total += n;
        }
        cpus += 1;
    }
    if cpus == 0 || sum != columns {
        return Err(format!("cpu {columns:?} != sum of {cpus} rows {sum:?}"));
    }
    Ok(Sample {
        ns: (start + end) / 2,
        columns,
        cpus,
    })
}

static START: OnceLock<Result<Sample, String>> = OnceLock::new();

fn watch() -> bool {
    std::env::args().any(|arg| arg == "limits/proc-window")
}

pub fn prepare() {
    let args: Vec<_> = std::env::args().collect();
    if args
        .windows(2)
        .any(|a| a[0] == "--case" && a[1] != "limits" && a[1] != "limits/proc-window")
    {
        return;
    }
    START.get_or_init(|| {
        let first = sample()?;
        if watch() {
            // Report the measured midpoint before the 120 s serial
            // silence deadline (scripts/metal/metal-boot).
            time::sleep_ms(90_000).map_err(|e| e.to_string())?;
            let mid = time::now_monotonic().map_err(|e| e.to_string())?.as_nanos();
            println!("proc-window elapsed={}ns cpus={}", mid - first.ns, first.cpus);
            time::sleep_ms(91_000).map_err(|e| e.to_string())?;
        }
        Ok(first)
    });
}

fn conservation() -> CaseResult {
    let first = START
        .get()
        .ok_or("missing CPU sample")?
        .as_ref()
        .map_err(Clone::clone)?;
    let last = sample()?;
    let dt = last.ns - first.ns;
    for s in [first, &last] {
        case_diagnostic(&format!(
            "proc-stat ns={} cpus={} cpu={:?}",
            s.ns, s.cpus, s.columns
        ));
    }
    check(
        first.cpus == last.cpus && dt > 0,
        "CPU count or time changed unexpectedly",
    )?;
    if watch() {
        check(dt >= 180_000_000_000, "short CPU measurement")?;
    }
    let mut ticks = 0i128;
    for (a, b) in first.columns.iter().zip(last.columns) {
        ticks += i128::from(b.checked_sub(*a).ok_or("CPU column went backwards")?);
    }
    // proc_stat(5), USER_HZ = 100. Compare before rounding elapsed time.
    let tick_ns = 10_000_000;
    let cpus = first.cpus as i128;
    let error = (ticks * tick_ns - cpus * dt).abs();
    check(
        error <= cpus * tick_ns,
        &format!("{ticks} ticks over {dt} ns on {cpus} CPUs"),
    )
}

pub fn run() -> CaseResult {
    let cpu = conservation();
    if watch() {
        // Report independently, even when an earlier check failed. In a
        // normal suite these run in their own proc-maps and ioprio cases.
        let maps = proc_maps_case::path_bytes();
        let priority = system_cases::ioprio();
        case_diagnostic(&format!(
            "proc-window maps={maps:?} ioprio={priority:?} cpu={cpu:?}"
        ));
        maps?;
        priority?;
    }
    cpu
}
