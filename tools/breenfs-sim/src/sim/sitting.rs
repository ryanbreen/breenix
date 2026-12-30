//! `sitting`: one mount driven through a rig sitting's sample sequence, so the
//! warmed mount's grant backlog builds as it does on the rig (design 9.3)
//! instead of being fitted. A paired round runs each case `round_size`
//! times back to back in the rig's case order, and the guest sits idle for
//! the rig's dispatch gap between samples (ssh, process start and the
//! receipt's reads). The other guest's rounds do not appear: the rig pauses
//! this guest's vCPUs and clock while they run.
use super::{costs, disk::SimDisk, engine, rows, world::*};
use libjson::{json, Value};
use std::sync::Arc;

pub struct Sitting {
    pub rounds: usize,
    pub round_size: usize,
    pub cases: Vec<String>,
}

fn per_sample(case: &str, sample: &rows::Sample) -> Value {
    let (value, unit) = match case {
        "fsync" => (sample.fsync.ns as f64 / sample.fsync.ops.max(1) as f64 / 1e3, "us/op"),
        "small-files" => (sample.create.ns as f64 / sample.create.ops.max(1) as f64 / 1e3, "us/op create"),
        "sequential" => (sample.seq_write.ns as f64 / sample.seq_write.ops.max(1) as f64 * 1024.0 / 1e9, "s/GiB write"),
        "walk" => (sample.walk.ns as f64 / 1e6, "ms walk"),
        "rewrite" => (sample.rewrite.iter().find(|(part, _)| *part == "order")
            .map_or(f64::NAN, |(_, time)| time.ns as f64 / time.ops.max(1) as f64 / 1e3), "us per 4 KiB again"),
        "file-map" => (sample.mmap.ns as f64 / 1e3, "us/op filesystem"),
        _ => (f64::NAN, "?"),
    };
    let (_, before, after) = sample.counters.last().expect("case counters");
    let d = after.delta(before);
    let get = |key: &str| d.get(key).copied().unwrap_or(0);
    let mut out = json!({
        "case": case,
        "value": (value * 1000.0).round() / 1000.0,
        "unit": unit,
        "commits": get("commit.publications"),
        "flushes": get("device.flushes"),
        "device_write_calls": get("device.write_calls"),
        "device_write_bytes": get("device.write_bytes"),
        "device_worker_wait_ns": get("engine.device_wait_wk_ns"),
        "checkpoint_data_runs": get("engine.checkpoint_data_runs"),
        "write_wait_ns": get("span.write.wait.ns"),
        "fsync_wait_ns": get("span.fsync.wait.ns"),
        "invalidations": get("path_cache.invalidations"),
        "invalidations_whole": sample.whole.as_ref().map(|(b, a)| a.delta(b).get("path_cache.invalidations").copied().unwrap_or(0)),
        "invalidation_sites_whole": sample.whole.as_ref().map(|(b, a)| {
            let d = a.delta(b);
            ["name", "attrs", "replace", "touch"].map(|site| d.get(&format!("path_invalidations.{site}")).copied().unwrap_or(0))
        }),
        "reservation_pressure": get("commit.reservation_pressure"),
        "create_wait_ms": get("span.create.wait.ns") as f64 / 1e6,
        "fg_mount_wait_ms": get("locks.fg_mount_wait_ns") as f64 / 1e6,
        "worker_hold_ms": get("locks.worker_hold_ns") as f64 / 1e6,
        "grants_next_after": after.values.get("ledger.grants_next").copied().unwrap_or(0),
        "charged_after": after.values.get("ledger.charged").copied().unwrap_or(0),
    });
    let spans: libjson::Map = d
        .iter()
        .filter(|(k, v)| (k.starts_with("span.") && k.ends_with(".ns") && **v > 0) || k.starts_with("tree.") || k.starts_with("journal")
            // Per-syscall time and its parts (`sys.open.create`, `sys.unlink.fs`): the M2 pieces per sample.
            || (k.starts_with("sys.") && **v > 0)
            // Mount-lock holds by phase and the lock counters: which hold a stalled sample waited on.
            || (k.starts_with("holds.") && **v > 0) || k.starts_with("locks."))
        .map(|(k, v)| (k.clone(), json!(v)))
        .collect();
    out["detail"] = Value::Object(spans);
    if case == "small-files" {
        out["stat_us"] = json!((sample.stat.ns as f64 / sample.stat.ops.max(1) as f64 / 1e3 * 1000.0).round() / 1000.0);
        out["unlink_us"] = json!((sample.unlink.ns as f64 / sample.unlink.ops.max(1) as f64 / 1e3 * 1000.0).round() / 1000.0);
    }
    if case == "file-map" {
        out["direct_publications"] = json!(sample.mmap_direct);
    }
    if case == "walk" {
        out["teardown_ms"] = json!(sample.teardown.ns as f64 / 1e6);
    }
    if case == "rewrite" {
        for (part, time) in &sample.rewrite {
            out[format!("{part}_ms")] = json!(time.ns as f64 / 1e6);
        }
    }
    if case == "small-files" {
        out["sync_ms"] = json!(sample.sync.ns as f64 / 1e6);
    }
    // Each extra phase's mount-lock holds by cost phase, commits and spans.
    for (phase, before, after) in &sample.phases {
        let d = after.delta(before);
        let detail: libjson::Map = d
            .iter()
            .filter(|(k, v)| **v > 0 && (k.starts_with("holds.") || k.starts_with("locks.")
                || k.starts_with("commit.") || k.starts_with("tree.") || k.starts_with("path_cache.")
                || k.starts_with("front.") || k.starts_with("ordered.")
                || (k.starts_with("span.") && k.ends_with(".ns"))))
            .map(|(k, v)| (k.clone(), json!(v)))
            .collect();
        out[format!("{phase}_detail")] = Value::Object(detail);
    }
    if case == "sequential" {
        out["mib"] = json!(sample.seq_write.ops);
        out["write_ns"] = json!(sample.seq_write.ns);
        out["final_fsync_ns"] = json!(get("sys.fsync.ns"));
        out["read_ms_per_gib"] = json!((sample.seq_read.ns as f64 / sample.seq_read.ops.max(1) as f64 * 1024.0 / 1e6 * 10.0).round() / 10.0);
    }
    out
}

/// bbench's receipt after each sample (userspace/commands/bbench/src/main.rs): write
/// the report, fsync it, then fsync the report directory.
fn report_fsync(world: &mut World, name: &str) {
    let dir = b"/reports";
    if world.stat(dir).is_err() {
        world.mkdir(dir, 0o755).expect("reports dir");
    }
    let path = format!("/reports/{name}.json");
    let fd = world.open(path.as_bytes(), O_WRONLY | O_CREAT | O_EXCL | O_CLOEXEC, 0o644).expect("report");
    world.write(fd, &[b'r'; 700]).expect("write report");
    world.fsync(fd).expect("fsync report");
    world.close(fd).expect("close report");
    let fd = world.open(dir, O_RDONLY | O_DIRECTORY | O_CLOEXEC, 0).expect("open reports");
    world.fsync(fd).expect("fsync reports");
    world.close(fd).expect("close reports");
}

/// Run the sitting on a fresh copy of `base` at `scale`.
pub fn run(base: &SimDisk, scale: rows::Scale, plan: &Sitting) -> Result<Value, String> {
    let disk = Arc::new(base.fork());
    engine::reset_time(1_000_000_000);
    let mut world = World::mount(disk).map_err(|e| format!("mount: errno {}", e.0))?;
    let mut samples = Vec::new();
    let mut n = 0;
    for round in 1..=plan.rounds {
        for case in &plan.cases {
            for _ in 0..plan.round_size {
                n += 1;
                let name = format!("{case}-{n}");
                let mut sample = rows::Sample::default();
                match case.as_str() {
                    "fsync" => rows::fsync(&mut world, &name, scale.fsyncs, &mut sample),
                    "small-files" => rows::small_files(&mut world, &name, scale.files, &mut sample),
                    "sequential" => rows::sequential(&mut world, &name, scale.sequential_mib, &mut sample),
                    "rewrite" => rows::rewrite(&mut world, &name, rows::REWRITE_MIB, &mut sample),
                    "walk" => rows::walk(&mut world, &name, scale.walk_files, &mut sample),
                    "file-map" => rows::file_map(&mut world, &name, scale.map_mib, &mut sample),
                    // Half a headline pair's compile-row target directories per
                    // sample, untimed, so it reports no sample.
                    "artifacts" => {
                        rows::artifacts(&mut world, &name, 38);
                        engine::idle(costs::RIG_DISPATCH_GAP_NS);
                        world.service();
                        continue;
                    }
                    other => return Err(format!("sitting: case {other} is not modeled")),
                }
                if std::env::var_os("BREENFS_SIM_REPORT_FSYNC").is_some() {
                    report_fsync(&mut world, &name);
                }
                let mut row = per_sample(case, &sample);
                row["round"] = json!(round);
                row["at_ms"] = json!(engine::fg_now() / 1_000_000);
                samples.push(row);
                engine::idle(costs::RIG_DISPATCH_GAP_NS);
                world.service();
            }
        }
        engine::with(|engine| engine.log.clear());
    }
    world.unmount();
    Ok(json!({ "rounds": plan.rounds, "round_size": plan.round_size, "cases": plan.cases, "samples": samples }))
}

pub fn print(result: &Value) {
    for case in result["cases"].as_array().into_iter().flatten() {
        let case = case.as_str().unwrap_or("?");
        let rows: Vec<&Value> =
            result["samples"].as_array().into_iter().flatten().filter(|s| s["case"] == case).collect();
        let values: Vec<String> = rows.iter().map(|s| format!("{}", s["value"])).collect();
        let commits: Vec<String> = rows.iter().map(|s| format!("{}", s["commits"])).collect();
        println!("{case} ({}): {}", rows.first().map_or("", |s| s["unit"].as_str().unwrap_or("")), values.join(" "));
        println!("{case} commits: {}", commits.join(" "));
        if case == "small-files" {
            let waits: Vec<String> = rows.iter().map(|s| format!("{:.1}", s["create_wait_ms"].as_f64().unwrap_or(0.0))).collect();
            println!("{case} create wait ms: {}", waits.join(" "));
        }
        for (key, label) in [("teardown_ms", "teardown ms"), ("sync_ms", "sync ms"), ("new_ms", "new ms"), ("order_ms", "in order ms"),
            ("random_ms", "at random ms"), ("order2_ms", "in order after random ms"), ("fsync100_ms", "fsync each 100 ms")] {
            let values: Vec<String> = rows.iter().filter_map(|s| s[key].as_f64()).map(|v| format!("{v:.2}")).collect();
            if !values.is_empty() {
                println!("{case} {label}: {}", values.join(" "));
            }
        }
    }
}
