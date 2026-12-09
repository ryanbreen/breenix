//! Command line: `run`, `quick`, `full`, `crash`, `diff`, `fault`.
use super::{counters, disk::SimDisk, engine, report, rows, world::World};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

const USAGE: &str = "usage: breenfs-sim <run|quick|full|sitting|crash|land-once|enospc|diff|fault|calibration|calibrate-sequential> [options]
  run   [--scale full|reduced] [--rounds N] [--image PATH] [--json OUT] [--no-crash]
  quick [--json OUT]        every row at reduced scale and a small crash set
  full  [--json OUT]        full-scale rows, 21-round aging, the bounded crash set, ENOSPC
  crash [--set small|full]  the crash cases only
  land-once [--files N] [--rounds R]  design 6.1: no frozen list applied twice
  enospc [CASE]             the ENOSPC cases (BREENFS_SIM_JOURNAL=0 skips the journal cases)
  fault SITE                one named fault site (child process of `full`)
  diff  A.json B.json
  calibration FULL.json --quick-secs S --full-secs S --out calibration.json
  calibrate-sequential SITTING.json --out calibration.json";

struct Args {
    rest: Vec<String>,
}

impl Args {
    fn value(&mut self, flag: &str) -> Option<String> {
        let index = self.rest.iter().position(|a| a == flag)?;
        self.rest.remove(index);
        (index < self.rest.len()).then(|| self.rest.remove(index))
    }
    fn flag(&mut self, flag: &str) -> bool {
        match self.rest.iter().position(|a| a == flag) {
            Some(index) => {
                self.rest.remove(index);
                true
            }
            None => false,
        }
    }
}

pub fn main() -> i32 {
    let mut argv: Vec<String> = std::env::args().skip(1).collect();
    if argv.is_empty() {
        eprintln!("{USAGE}");
        return 2;
    }
    let command = argv.remove(0);
    let mut args = Args { rest: argv };
    let started = Instant::now();
    // Mounts use the v2 journal feature (design 2.1), as the kernel's do;
    // BREENFS_SIM_JOURNAL=0 measures the volume without it.
    let journal = std::env::var_os("BREENFS_SIM_JOURNAL").is_none_or(|v| v != "0");
    crate::breenfs::journal_apply::FEATURE.store(journal, std::sync::atomic::Ordering::Relaxed);
    // BREENFS_SIM_PER_FILE=0: an fsync's entry carries each dirty file's
    // pages (M1) instead of the fsynced file's and renamed files' (DEV-297(5c),
    // design 3.9, the default).
    if std::env::var_os("BREENFS_SIM_PER_FILE").is_some_and(|v| v == "0") {
        crate::breenfs::journal_apply::PER_FILE.store(false, std::sync::atomic::Ordering::Relaxed);
    }
    // Journalled mounts take creates, unlinks and those files' inode edits
    // through the front end (design 7), as the kernel does by default;
    // BREENFS_SIM_FRONT=0 measures them without it.
    if std::env::var_os("BREENFS_SIM_FRONT").is_some_and(|v| v == "0") {
        crate::breenfs::front::FEATURE.store(false, std::sync::atomic::Ordering::Relaxed);
    }
    engine::install();
    counters::start();
    let result = match command.as_str() {
        "run" => {
            let scale = match args.value("--scale").as_deref() {
                Some("full") => rows::FULL,
                _ => rows::REDUCED,
            };
            let aging = args.value("--rounds").map_or(0, |r| r.parse().unwrap());
            let reps = args.value("--reps").map_or(3, |r| r.parse().unwrap());
            let crash = (!args.flag("--no-crash")).then_some("small");
            let enospc = args.flag("--enospc");
            let image = args.value("--image").map(PathBuf::from);
            let plan = Plan { scale, reps, aging, crash, enospc };
            run_plan(plan, image, args.value("--json"), started).map(drop)
        }
        "quick" => {
            let plan = Plan { scale: rows::REDUCED, reps: 3, aging: 0, crash: Some("small"), enospc: false };
            run_plan(plan, None, args.value("--json"), started).map(drop)
        }
        "full" => {
            let plan = Plan { scale: rows::FULL, reps: 5, aging: 21, crash: Some("full"), enospc: true };
            run_plan(plan, None, args.value("--json"), started).map(drop)
        }
        "sitting" => {
            let scale = match args.value("--scale").as_deref() {
                Some("reduced") => rows::REDUCED,
                _ => rows::FULL,
            };
            let plan = super::sitting::Sitting {
                rounds: args.value("--rounds").map_or(3, |r| r.parse().unwrap()),
                round_size: args.value("--round-size").map_or(8, |r| r.parse().unwrap()),
                cases: args
                    .value("--cases")
                    .unwrap_or_else(|| "fsync,small-files,sequential".into())
                    .split(',')
                    .map(str::to_string)
                    .collect(),
            };
            let out = args.value("--json");
            default_image()
                .and_then(|image| SimDisk::from_sparse_file(&image).map_err(|e| format!("{}: {e}", image.display())))
                .and_then(|base| super::sitting::run(&base, scale, &plan))
                .and_then(|result| {
                    super::sitting::print(&result);
                    match out {
                        Some(path) => std::fs::write(&path, serde_json::to_string_pretty(&result).unwrap())
                            .map_err(|e| format!("{path}: {e}")),
                        None => Ok(()),
                    }
                })
        }
        "crash" => {
            let set = args.value("--set").unwrap_or_else(|| "small".into());
            let result = super::crash::run(&set);
            println!("{result}");
            if result["failed"].as_u64() == Some(0) { Ok(()) } else { Err("crash cases failed".into()) }
        }
        "land-once" => {
            let files = args.value("--files").map_or(2_000, |n| n.parse().unwrap());
            let rounds = args.value("--rounds").map_or(3, |n| n.parse().unwrap());
            let result = land_once(files, rounds, args.value("--image").map(PathBuf::from));
            println!("{result}");
            if result["passed"].as_bool() == Some(true) { Ok(()) } else { Err("a frozen list was applied twice, or no landing window was seen".into()) }
        }
        "enospc" => {
            let result = super::crash::enospc(args.rest.first().map(String::as_str));
            println!("{result}");
            if result["failed"].as_u64() == Some(0) { Ok(()) } else { Err("ENOSPC cases failed".into()) }
        }
        "fault" => match args.rest.as_slice() {
            [site] => {
                let result = super::crash::fault_site(site);
                println!("{result}");
                Ok(())
            }
            _ => Err(USAGE.into()),
        },
        "calibration" => {
            let quick: f64 = args.value("--quick-secs").and_then(|s| s.parse().ok()).unwrap_or(f64::NAN);
            let full: f64 = args.value("--full-secs").and_then(|s| s.parse().ok()).unwrap_or(f64::NAN);
            let out = args.value("--out");
            match (args.rest.as_slice(), out) {
                ([run], Some(out)) => (|| -> Result<(), String> {
                    let text = std::fs::read_to_string(run).map_err(|e| e.to_string())?;
                    let run: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
                    let gate = report::calibration(&run, quick, full);
                    std::fs::write(&out, serde_json::to_string_pretty(&gate).unwrap() + "\n").map_err(|e| e.to_string())?;
                    println!("calibration pass: {}", gate["pass"]);
                    Ok(())
                })(),
                _ => Err(USAGE.into()),
            }
        }
        "calibrate-sequential" => {
            let out = args.value("--out");
            match (args.rest.as_slice(), out) {
                ([run], Some(out)) => (|| -> Result<(), String> {
                    let read = |path: &str| -> Result<Value, String> {
                        let text = std::fs::read_to_string(path).map_err(|error| format!("{path}: {error}"))?;
                        serde_json::from_str(&text).map_err(|error| format!("{path}: {error}"))
                    };
                    let mut gate = read(&out)?;
                    report::calibrate_sequential(&mut gate, &read(run)?)?;
                    std::fs::write(&out, serde_json::to_string_pretty(&gate).unwrap() + "\n")
                        .map_err(|error| format!("{out}: {error}"))?;
                    println!("sequential calibration pass: {} (overall: {})", gate["sequential_write"]["pass"], gate["pass"]);
                    Ok(())
                })(),
                _ => Err(USAGE.into()),
            }
        }
        "diff" => {
            let read = |p: &str| -> Value { serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap() };
            match args.rest.as_slice() {
                [a, b] => {
                    report::diff(&read(a), &read(b));
                    Ok(())
                }
                _ => Err(USAGE.into()),
            }
        }
        _ => Err(USAGE.into()),
    };
    match result {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("breenfs-sim: {error}");
            1
        }
    }
}

/// The rig's root image for main 42b5f29d0, or `BREENFS_SIM_IMAGE`.
pub fn default_image() -> Result<PathBuf, String> {
    if let Some(path) = std::env::var_os("BREENFS_SIM_IMAGE") {
        return Ok(path.into());
    }
    let root = PathBuf::from(std::env::var_os("HOME").ok_or("HOME unset")?).join("Library/Caches/breenix-bench/breenix-arm64");
    let want = std::env::var("BREENFS_SIM_IMAGE_COMMIT").unwrap_or_else(|_| "42b5f29d0".into());
    let mut found: Vec<(std::time::SystemTime, PathBuf)> = Vec::new();
    for entry in std::fs::read_dir(&root).map_err(|e| format!("{}: {e}", root.display()))? {
        let dir = entry.map_err(|e| e.to_string())?.path();
        let Ok(text) = std::fs::read_to_string(dir.join("build.json")) else { continue };
        let Ok(build) = serde_json::from_str::<Value>(&text) else { continue };
        if build["commit"].as_str().is_some_and(|c| c.starts_with(&want)) && dir.join("root.raw").exists() {
            let modified = std::fs::metadata(dir.join("root.raw")).and_then(|m| m.modified()).map_err(|e| e.to_string())?;
            found.push((modified, dir.join("root.raw")));
        }
    }
    found.sort();
    found.pop().map(|(_, path)| path).ok_or_else(|| format!("no rig root image for commit {want}; set BREENFS_SIM_IMAGE"))
}

/// Design 6.1, land once: `rounds` walk fixtures on one fresh volume (or a
/// copy of `image`), each frozen in the background with N+1 logging while N
/// is frozen, then settled by an rmdir between N's install and the replay's
/// swap (`rows::land_once`). A frozen generation's list is applied by its
/// checkpoint, and by a foreground settle before N's install when the
/// scratch fork needs it; a settle after the install (`front.frozen_landing`)
/// applies it a second time. Passes when no list was applied that second
/// time and each round's rmdir met the window open, so the case is not
/// vacuous.
fn land_once(files: usize, rounds: usize, image: Option<PathBuf>) -> Value {
    let disk = match image {
        Some(path) => SimDisk::from_sparse_file(&path).map_err(|e| format!("{}: {e}", path.display())),
        None => super::image::mkfs(1 << 30).map(|image| SimDisk::from_bytes(&image)),
    };
    let disk = match disk {
        Ok(disk) => disk,
        Err(error) => return json!({ "passed": false, "error": error }),
    };
    engine::reset_time(1_000_000_000);
    let mut world = match World::mount(Arc::new(disk)) {
        Ok(world) => world,
        Err(error) => return json!({ "passed": false, "error": format!("mount: errno {}", error.0) }),
    };
    let keys = ["front.frozen_lists", "front.checkpoint_lists", "front.frozen_early", "front.frozen_landing", "front.landing_waits"];
    let mut each = Vec::new();
    let mut total = std::collections::BTreeMap::<&str, u64>::new();
    let mut windows = 0u64;
    for round in 1..=rounds {
        let (before, after, records, open) = rows::land_once(&mut world, &format!("land-once-{round}"), files);
        windows += u64::from(open);
        let delta = after.delta(&before);
        let mut row: serde_json::Map<String, Value> = keys
            .iter()
            .map(|key| {
                let value = delta.get(*key).copied().unwrap_or(0);
                *total.entry(key).or_default() += value;
                (key.to_string(), json!(value))
            })
            .collect();
        row.insert("replay_records_while_frozen".into(), json!(records));
        row.insert("window_open_at_rmdir".into(), json!(open));
        each.push(Value::Object(row));
    }
    world.unmount();
    let landing = total.get("front.frozen_landing").copied().unwrap_or(0);
    json!({
        "files": files,
        "rounds": each,
        "total": total,
        "windows": windows,
        "passed": landing == 0 && windows == rounds as u64,
    })
}

/// One mount of a fresh copy of `base`, one round of the cases.
fn fresh_round(base: &SimDisk, scale: rows::Scale) -> Result<rows::Sample, String> {
    let disk = Arc::new(base.fork());
    engine::reset_time(1_000_000_000);
    let mut world = World::mount(disk).map_err(|e| format!("mount: errno {}", e.0))?;
    let sample = rows::round(&mut world, 1, scale);
    let log = engine::take_log();
    // BREENFS_SIM_IO_LOG=FILE: each device request of the first sample, one
    // JSON line each (virtual start and end, kind, offset, bytes, timeline).
    if let Some(path) = std::env::var_os("BREENFS_SIM_IO_LOG") {
        if !std::path::Path::new(&path).exists() {
            let lines: Vec<String> = log
                .iter()
                .map(|r| {
                    json!({"at_ns": r.at_ns, "done_ns": r.done_ns, "kind": format!("{:?}", r.kind),
                        "offset": r.offset, "len": r.len, "worker": r.worker})
                    .to_string()
                })
                .collect();
            std::fs::write(&path, lines.join("\n") + "\n").map_err(|e| format!("io log: {e}"))?;
        }
    }
    world.unmount();
    Ok(sample)
}

pub struct Plan {
    pub scale: rows::Scale,
    /// Fresh samples, each on its own mount; rows report their median.
    pub reps: usize,
    /// Rounds on one mount (the rig's pairs), 0 to skip aging.
    pub aging: usize,
    pub crash: Option<&'static str>,
    pub enospc: bool,
}

pub fn run_plan(plan: Plan, image: Option<PathBuf>, json_out: Option<String>, started: Instant) -> Result<Value, String> {
    // BREENFS_SIM_FSYNCS=N: fsync calls per round instead of the scale's 32.
    // The rig's paired rounds run 8 samples of 1,000 calls each before
    // small-files, and journal-served fsyncs leave that much checkpoint work
    // to the next case (rig-check-1.md).
    let fsyncs = match std::env::var("BREENFS_SIM_FSYNCS") {
        Ok(text) => text.parse().map_err(|_| format!("BREENFS_SIM_FSYNCS={text}: not a count"))?,
        Err(_) => plan.scale.fsyncs,
    };
    let plan = Plan { scale: rows::Scale { fsyncs, ..plan.scale }, ..plan };
    let image = match image {
        Some(path) => path,
        None => default_image()?,
    };
    let loaded = Instant::now();
    let base = SimDisk::from_sparse_file(&image).map_err(|e| format!("{}: {e}", image.display()))?;
    let load_secs = loaded.elapsed().as_secs_f64();
    let mut samples = Vec::new();
    for _ in 0..plan.reps.max(1) {
        samples.push(fresh_round(&base, plan.scale)?);
    }
    // Counters come from the first sample; the others say whether they agree
    // (a timer-driven publication can fall differently with native timing).
    let case_counters = |sample: &rows::Sample| {
        let mut cases = serde_json::Map::new();
        for (case, before, after) in &sample.counters {
            cases.insert(case.clone(), json!(after.delta(before)));
        }
        cases
    };
    let first = case_counters(&samples[0]);
    let mut disagree = Vec::new();
    for sample in &samples[1..] {
        let other = case_counters(sample);
        for (case, counters) in &first {
            for (key, _) in report::SHOWN {
                if key.starts_with("locks.fg_mount_attempts") {
                    continue;
                }
                let a = counters.get(key);
                let b = other.get(case).and_then(|c| c.get(key));
                if a != b {
                    disagree.push(format!("{case} {key}: {a:?} vs {b:?}"));
                }
            }
        }
    }
    let mut aging = Vec::new();
    if plan.aging > 1 {
        let disk = Arc::new(base.fork());
        engine::reset_time(1_000_000_000);
        let mut world = World::mount(disk).map_err(|e| format!("mount: errno {}", e.0))?;
        for round in 1..=plan.aging {
            use crate::block::cache::measurement::{commit_visits, commits};
            let (commits_before, visits_before) = (commits(), commit_visits());
            let sample = rows::round(&mut world, round, plan.scale);
            let (round_commits, round_visits) = (commits() - commits_before, commit_visits() - visits_before);
            let rows_json = report::rows_json(&sample);
            let small = sample.counters.iter().find(|(c, _, _)| c == "small-files").map(|(_, b, a)| a.delta(b));
            let fsync = sample.counters.iter().find(|(c, _, _)| c == "fsync").map(|(_, b, a)| a.delta(b));
            let per_fsync = |key: &str| {
                fsync.as_ref().and_then(|d| d.get(key).copied()).map(|v| v as f64 / plan.scale.fsyncs as f64)
            };
            aging.push(json!({
                "fsync_per_call": {
                    "write_bytes": per_fsync("device.write_bytes"),
                    "write_calls": per_fsync("device.write_calls"),
                    "flushes": per_fsync("device.flushes"),
                    "node_writes": per_fsync("tree.node_writes"),
                    "node_reads": per_fsync("tree.node_reads"),
                    "node_cache_misses": per_fsync("tree.node_cache_misses"),
                    "device_wait_fg_ns": per_fsync("engine.device_wait_fg_ns"),
                    "device_wait_wk_ns": per_fsync("engine.device_wait_wk_ns"),
                    "mount_wait_ns": per_fsync("locks.fg_mount_wait_ns"),
                    "worker_hold_ns": per_fsync("locks.worker_hold_ns"),
                    "read_calls": per_fsync("device.read_calls"),
                },
                "round": round,
                "rows": rows_json.as_array().unwrap().iter().map(|r| json!([r["row"], r["sim"]])).collect::<Vec<_>>(),
                "stat_locks_per_call": sample.stat_locks as f64 / plan.scale.files as f64,
                "small_files_commits": small.as_ref().and_then(|d| d.get("commit.publications").copied()),
                "ledger_charged": small.as_ref().and_then(|d| d.get("ledger.charged").copied()),
                // The buffer cache's group submissions in the round, and the
                // index entries they visited (DEV-297(6)).
                "cache_commits": round_commits,
                "cache_commit_visits": round_visits,
            }));
            engine::with(|engine| engine.log.clear());
        }
        world.unmount();
    }
    // The warmed mount with the journal, as rig check 1's profile ran: one
    // mount, the profile's cases in its order, 3 samples each; the counters
    // compare samples after the first with that profile's (report.rs).
    let warmed = if plan.aging > 1 {
        use crate::breenfs::journal_apply::FEATURE;
        use std::sync::atomic::Ordering::Relaxed;
        let was = FEATURE.swap(true, Relaxed);
        let sitting = super::sitting::Sitting {
            rounds: 1,
            round_size: 3,
            cases: vec!["fsync".into(), "small-files".into(), "sequential".into()],
        };
        let result = super::sitting::run(&base, plan.scale, &sitting);
        FEATURE.store(was, Relaxed);
        Some(result?)
    } else {
        None
    };
    let crash_json = plan.crash.map(super::crash::run);
    let enospc_json = plan.enospc.then(|| json!({"enospc": super::crash::enospc(None), "faults": super::crash::faults()}));
    let vfs_pieces: Vec<_> = samples.iter().filter_map(|sample| {
        let pieces = sample.vfs_pieces.as_ref()?;
        Some(json!({
            "create_namei_ns_per_open": pieces.open_namei_ns as f64 / sample.create.ops as f64,
            "create_namei_ns_per_component": pieces.open_namei_ns as f64 / sample.create_components as f64,
            "cached_stat_ns_per_hit": (pieces.cached_stats != 0)
                .then(|| pieces.cached_stat_ns as f64 / pieces.cached_stats as f64),
            "cached_stat_hits": pieces.cached_stats,
            "stats": sample.stat.ops,
            "fd_install_modeled_ns": super::costs::FD_INSTALL_NS,
            "path_syscall_modeled_ns": super::costs::SYSCALL_NS
                + super::costs::CREDS_SNAPSHOT_NS + super::costs::PATH_COPY_IN_NS,
        }))
    }).collect();
    let mut run = json!({
        "image": image.file_name().map(|n| n.to_string_lossy().to_string()),
        "scale": format!("{:?}", plan.scale),
        "reps": plan.reps,
        "variant": std::env::var("BREENFS_SIM_VARIANT").unwrap_or_else(|_| "baseline".into()),
        "rows": report::rows_json_median(&samples),
        "rows_each": samples.iter().map(report::rows_json).collect::<Vec<_>>(),
        "cases": first,
        "counters_disagree": disagree,
        "aging": if aging.is_empty() { Value::Null } else { Value::Array(aging) },
        "warmed": warmed.unwrap_or(Value::Null),
        "crash": crash_json.unwrap_or(Value::Null),
        "enospc": enospc_json.unwrap_or(Value::Null),
        "image_load_secs": report::round(load_secs),
        "event_cost_ns": report::round(engine::with(|engine| engine.event_cost_ns)),
        "spikes": json!({"minimal_fsync": super::spikes::minimal_fsync(32)}),
    });
    if !vfs_pieces.is_empty() {
        run["vfs_pieces_each"] = json!(vfs_pieces);
    }
    run["wall_secs"] = json!(report::round(started.elapsed().as_secs_f64()));
    report::print_table(&run);
    if let Some(out) = json_out {
        std::fs::write(&out, serde_json::to_string_pretty(&run).unwrap()).map_err(|e| format!("{out}: {e}"))?;
    }
    Ok(run)
}
