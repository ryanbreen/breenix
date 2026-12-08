//! The per-run table and JSON, and `diff` between two runs' JSON.
use super::rows::Sample;
use serde_json::{json, Value};

/// A bbench row: the rig's Breenix value the calibration gate compares with,
/// and Linux's paired median (hl-buddy-20261206-a), in the row's unit.
///
/// `rig` is the median of the first paired round (8 samples, the rig's
/// closest to a fresh mount) of rig check 1's before half: main 1bc381897,
/// series bfs2-rc1-base-1bc3818-20261206-a, the sitting whose profile the
/// guest constants in costs.rs come from (design 9.3). `rig_42b` is the
/// earlier reference, main 42b5f29d0's fresh value (fsprof-42b5f29-20261206-a);
/// main's guest costs moved between the two (K4, the wake policy), and the
/// constants are not from that profile. driver-mmap keeps the earlier value:
/// rig check 1 did not run file-map. walk has no rig check 1 value either;
/// its reference is the headline of record's Breenix median
/// (hl-main-8cfc841dd-20261207-a, DEV-299(3e)). Sitting 3's walk profile on
/// that commit puts the row in the kernel's directory reads and opens
/// (getdents64 7.4 us per call, user time under 1% of the window), the part
/// the simulator runs, so the row has no outside part.
pub struct RowDef {
    pub id: &'static str,
    pub unit: &'static str,
    pub rig: Option<f64>,
    pub rig_42b: Option<f64>,
    pub linux: f64,
    /// Time of the row outside the simulated filesystem part, from the rig
    /// (driver-mmap only: the mmap syscall's VMA work).
    pub outside: f64,
}

pub const ROWS: [RowDef; 8] = [
    RowDef { id: "disk.create", unit: "us/op", rig: Some(14.81), rig_42b: Some(14.9), linux: 4.11961235, outside: 0.0 },
    RowDef { id: "disk.stat", unit: "us/op", rig: Some(1.322), rig_42b: Some(1.56), linux: 0.5227209, outside: 0.0 },
    RowDef { id: "disk.unlink", unit: "us/op", rig: Some(19.24), rig_42b: Some(14.4), linux: 2.66483615, outside: 0.0 },
    RowDef { id: "disk.walk", unit: "ms/10k", rig: Some(2.0875415), rig_42b: None, linux: 1.243055, outside: 0.0 },
    RowDef { id: "disk.fsync", unit: "ms/op", rig: Some(0.658), rig_42b: Some(0.745), linux: 0.308025, outside: 0.0 },
    RowDef { id: "disk.sequential-write", unit: "s/GiB", rig: Some(0.5814), rig_42b: Some(0.635), linux: 0.3382418925, outside: 0.0 },
    RowDef { id: "disk.sequential-read", unit: "ms/GiB", rig: Some(77.26), rig_42b: Some(69.9), linux: 53.4128665, outside: 0.0 },
    RowDef { id: "memory.driver-mmap(fs)", unit: "us/op", rig: Some(1.55), rig_42b: Some(1.55), linux: 1.125, outside: 1.70 },
];

pub fn row_value(sample: &Sample, id: &str) -> Option<f64> {
    let per = |t: &super::rows::Timed, scale: f64| (t.ops != 0).then(|| t.ns as f64 / t.ops as f64 * scale);
    match id {
        "disk.create" => per(&sample.create, 1e-3),
        "disk.stat" => per(&sample.stat, 1e-3),
        "disk.unlink" => per(&sample.unlink, 1e-3),
        "disk.walk" => per(&sample.walk, 1e-6 * 10_000.0),
        "disk.fsync" => per(&sample.fsync, 1e-6),
        "disk.sequential-write" => per(&sample.seq_write, 1e-9 * 1024.0),
        "disk.sequential-read" => per(&sample.seq_read, 1e-6 * 1024.0),
        "memory.driver-mmap(fs)" => per(&sample.mmap, 1e-3),
        _ => None,
    }
}

pub fn rows_json(sample: &Sample) -> Value {
    rows_json_with(|id| row_value(sample, id))
}

/// Each row's median over repeated samples.
pub fn rows_json_median(samples: &[Sample]) -> Value {
    rows_json_with(|id| {
        let mut values: Vec<f64> = samples.iter().filter_map(|s| row_value(s, id)).collect();
        values.sort_by(|a, b| a.partial_cmp(b).unwrap());
        (!values.is_empty()).then(|| values[values.len() / 2])
    })
}

pub fn rows_json_with(value: impl Fn(&str) -> Option<f64>) -> Value {
    let rows: Vec<Value> = ROWS
        .iter()
        .filter_map(|def| {
            let sim = value(def.id)?;
            let ratio = (sim + def.outside) / def.linux;
            let error = def.rig.map(|rig| (sim - rig) / rig * 100.0);
            Some(json!({
                "row": def.id, "unit": def.unit, "sim": round(sim), "rig": def.rig, "rig_42b": def.rig_42b,
                "linux": round(def.linux), "ratio": round(ratio),
                "rig_ratio": def.rig.map(|rig| round((rig + def.outside) / def.linux)),
                "error_pct": error.map(round),
            }))
        })
        .collect();
    Value::Array(rows)
}

pub fn round(value: f64) -> f64 {
    (value * 1000.0).round() / 1000.0
}

/// The counters each case's table line shows.
pub const SHOWN: [(&str, &str); 12] = [
    ("device.write_bytes", "bytes written"),
    ("device.write_calls", "write calls"),
    ("device.flushes", "flushes"),
    ("tree.node_writes", "node writes"),
    ("tree.node_reads", "node reads"),
    ("tree.node_decodes", "node decodes"),
    ("tree.fs_reservation_walks", "FS reservation walks"),
    ("tree.space_reservation_walks", "SPACE reservation walks"),
    ("locks.fg_mount_attempts", "mount-lock attempts"),
    ("locks.fg_mount_waits", "mount-lock waits"),
    ("commit.publications", "commits"),
    ("path_cache.invalidations", "path-cache invalidations"),
];

pub fn print_table(run: &Value) {
    println!("{:<24} {:>12} {:>10} {:>10} {:>8} {:>9}", "row", "sim", "rig", "error%", "ratio", "rig ratio");
    for row in run["rows"].as_array().into_iter().flatten() {
        let opt = |v: &Value| v.as_f64().map_or("-".to_string(), |x| format!("{x:.3}"));
        println!(
            "{:<24} {:>12} {:>10} {:>10} {:>8} {:>9}  {}",
            row["row"].as_str().unwrap_or(""),
            opt(&row["sim"]),
            opt(&row["rig"]),
            opt(&row["error_pct"]),
            opt(&row["ratio"]),
            opt(&row["rig_ratio"]),
            row["unit"].as_str().unwrap_or(""),
        );
    }
    if let Some(cases) = run["cases"].as_object() {
        for (case, counters) in cases {
            let line: Vec<String> = SHOWN
                .iter()
                .filter_map(|(key, label)| counters.get(*key).and_then(Value::as_u64).map(|v| format!("{label} {v}")))
                .collect();
            println!("{case}: {}", line.join(", "));
        }
    }
    if let Some(aging) = run["aging"].as_array() {
        for round in aging {
            println!(
                "aging round {}: {} (cache commits {}, entries visited {})",
                round["round"], round["rows"], round["cache_commits"], round["cache_commit_visits"]
            );
        }
    }
    if !run["crash"].is_null() {
        println!("crash: {}", run["crash"]);
    }
    if !run["enospc"].is_null() {
        println!("enospc: {} failed; faults: {} failed", run["enospc"]["enospc"]["failed"], run["enospc"]["faults"]["failed"]);
    }
    println!("spike minimal fsync: {}", run["spikes"]["minimal_fsync"]);
    if crate::breenfs::front::enabled() {
        use crate::breenfs::front::counters as c;
        use std::sync::atomic::Ordering::Relaxed;
        println!(
            "front: creates {}, unlinks {} ({} cancelled their create), inode edits {}, applied at checkpoints {}, materialized {} ({} changes), full-list waits {}, declines {:?}, priced nodes {}, grant blocks settled at preparation {}",
            c::CREATES.load(Relaxed), c::UNLINKS.load(Relaxed), c::CANCELLED.load(Relaxed), c::INODE_EDITS.load(Relaxed),
            c::APPLIED_CHANGES.load(Relaxed), c::MATERIALIZED.load(Relaxed), c::MATERIALIZED_CHANGES.load(Relaxed),
            c::WAITS.load(Relaxed), c::DECLINES.each_ref().map(|d| d.load(Relaxed)),
            c::PRICED_NODES.load(Relaxed), c::SETTLED_BLOCKS.load(Relaxed),
        );
    }
    println!("wall {:.1} s", run["wall_secs"].as_f64().unwrap_or(0.0));
}

/// The calibration gate against main 42b5f29d0 (tools/breenfs-sim/README.md):
/// each row with a rig value within 25% of it, fresh, and the exact
/// counters. `quick_secs` and `full_secs` are the script's measured times.
pub fn calibration(run: &Value, quick_secs: f64, full_secs: f64) -> Value {
    let mut pass = true;
    let mut rows = Vec::new();
    for row in run["rows"].as_array().into_iter().flatten() {
        let (Some(rig), Some(sim)) = (row["rig"].as_f64(), row["sim"].as_f64()) else { continue };
        let error = (sim - rig) / rig * 100.0;
        // DEV-299(3d): the mmap row is reported but not gated until M3
        // changes mapping; the rig's headline carries it.
        if row["row"].as_str().is_some_and(|name| name.starts_with("memory.driver-mmap")) {
            rows.push(json!({"row": row["row"], "rig": rig, "sim": sim, "error_pct": round(error), "gated": false}));
            continue;
        }
        pass &= error.abs() <= 25.0;
        rows.push(json!({"row": row["row"], "rig": rig, "sim": sim, "error_pct": round(error), "pass": error.abs() <= 25.0}));
    }
    let case = |name: &str, key: &str| run["cases"][name][key].as_f64().unwrap_or(f64::NAN);
    let fsyncs = case("fsync", "commit.publications").max(1.0);
    let counters = [
        // "About 79 KiB": within a tenth.
        ("fsync KiB written per 4 KiB append", json!(79), case("fsync", "device.write_bytes") / fsyncs / 1024.0, (|s: f64| (s - 79.0).abs() <= 7.9) as fn(f64) -> bool),
        ("fsync flushes per call", json!(2), case("fsync", "device.flushes") / fsyncs, (|s: f64| s == 2.0) as fn(f64) -> bool),
        // Re-referenced on main 35bb0df7d's fresh profile (DEV-298(3d), sitting
        // bfs2-s2-mainfresh-35bb0df-20261206): 12 publications started in the
        // case, 11 completed by the after snapshot with the 12th in flight, and
        // 22 flushes completed (2 per publication), so 12 and 24 stand.
        ("sequential-write publications", json!(12), case("sequential", "commit.publications"), (|s: f64| s == 12.0) as fn(f64) -> bool),
        ("sequential-write flushes", json!(24), case("sequential", "device.flushes"), (|s: f64| s == 24.0) as fn(f64) -> bool),
        // Rig check 1's profile (journal kernel 221f5a8, the profile the
        // constants come from) against the warmed sitting with the journal:
        // the median of the samples after the first.
        ("warmed small-files commits per sample (rig check 1 profile)", json!(3), warmed(run, "small-files", "commits"), (|s: f64| s == 3.0) as fn(f64) -> bool),
        ("warmed sequential-write publications (rig check 1 profile)", json!(8), warmed(run, "sequential", "commits"), (|s: f64| s == 8.0) as fn(f64) -> bool),
        // Exact. The profile's window also holds the rig's own calls between
        // its snapshots (104 more creates, 101 rmdirs, 2 renames, 3 setattrs),
        // which the simulator does not make.
        ("warmed small-files path-cache invalidations (rig check 1 profile)", json!(70735), warmed(run, "small-files", "invalidations_whole"), (|s: f64| s == 70735.0) as fn(f64) -> bool),
    ];
    let counters: Vec<Value> = counters
        .into_iter()
        .map(|(name, rig, sim, ok)| {
            pass &= ok(sim);
            json!({"name": name, "rig": rig, "sim": round(sim), "pass": ok(sim)})
        })
        .collect();
    json!({
        "pass": pass,
        "rows": rows,
        "counters": counters,
        "quick_secs": quick_secs,
        "full_secs": full_secs,
        "aging": run["aging"],
        "crash": run["crash"],
        "enospc": run["enospc"],
        "spikes": run["spikes"],
        "notes": [],
    })
}

/// Refresh the isolated sequential check against its recorded rig sample.
/// The historical mixed-workload gate still reflects its original rows and
/// counters. DEV-299(3d) reports mmap without gating it until M3.
pub fn calibrate_sequential(calibration: &mut Value, run: &Value) -> Result<(), String> {
    let [sample] = run["samples"].as_array().map(Vec::as_slice).unwrap_or_default() else {
        return Err("sequential calibration needs one sample".into());
    };
    if sample["case"] != "sequential" || sample["mib"] != 1024 {
        return Err("sequential calibration needs the full 1 GiB sequential case".into());
    }
    let sequential = &mut calibration["sequential_write"];
    let mut pass = true;
    for (key, field, band) in [
        ("publications", "commits", 0.0),
        ("flushes", "flushes", 0.0),
        ("admission_wait_ns", "write_wait_ns", 25.0),
        ("write_ns", "write_ns", 25.0),
        ("final_fsync_ns", "final_fsync_ns", 25.0),
    ] {
        let rig = sequential["counters"][key]["rig"].as_u64()
            .ok_or_else(|| format!("missing reference counter {key}"))?;
        let sim = sample[field].as_u64().ok_or_else(|| format!("missing simulator counter {field}"))?;
        let within_band = if band == 0.0 {
            sim == rig
        } else {
            (sim.abs_diff(rig) as f64) * 100.0 <= (rig as f64) * band
        };
        let row = &mut sequential["counters"][key];
        row["sim"] = json!(sim);
        row["pass"] = json!(within_band);
        if band != 0.0 {
            row["error_pct"] = json!(round((sim as f64 - rig as f64) * 100.0 / rig as f64));
            row["band_pct"] = json!(band);
        }
        pass &= within_band;
    }
    sequential["pass"] = json!(pass);
    for row in calibration["rows"].as_array_mut().into_iter().flatten() {
        if row["row"] == "memory.driver-mmap(fs)" {
            row["gated"] = json!(false);
            row.as_object_mut().unwrap().remove("pass");
        }
        if row["gated"] != false {
            pass &= row["pass"] == true;
        }
    }
    for counter in calibration["counters"].as_array().into_iter().flatten() {
        pass &= counter["pass"] == true;
    }
    calibration["pass"] = json!(pass);
    Ok(())
}

/// The warmed sitting's median of `key` over `case`'s samples after the
/// first (NaN without a warmed run).
fn warmed(run: &Value, case: &str, key: &str) -> f64 {
    let mut values: Vec<f64> = run["warmed"]["samples"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|s| s["case"] == case)
        .skip(1)
        .filter_map(|s| s[key].as_f64())
        .collect();
    if values.is_empty() {
        return f64::NAN;
    }
    values.sort_by(f64::total_cmp);
    values[values.len() / 2]
}

/// `sim diff a.json b.json`: each row's and counter's change.
pub fn diff(a: &Value, b: &Value) {
    let rows = |run: &Value| -> Vec<(String, f64)> {
        run["rows"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|row| Some((row["row"].as_str()?.to_string(), row["sim"].as_f64()?)))
            .collect()
    };
    let rb = rows(b);
    println!("{:<24} {:>12} {:>12} {:>9}", "row", "a", "b", "change%");
    for (name, va) in rows(a) {
        if let Some((_, vb)) = rb.iter().find(|(n, _)| *n == name) {
            println!("{name:<24} {va:>12.3} {vb:>12.3} {:>9.1}", (vb - va) / va * 100.0);
        }
    }
    if let (Some(ca), Some(cb)) = (a["cases"].as_object(), b["cases"].as_object()) {
        for (case, counters) in ca {
            let Some(other) = cb.get(case).and_then(Value::as_object) else { continue };
            for (key, value) in counters.as_object().into_iter().flatten() {
                let (Some(x), Some(y)) = (value.as_u64(), other.get(key).and_then(Value::as_u64)) else { continue };
                if x != y && SHOWN.iter().any(|(k, _)| k == key) {
                    println!("{case} {key}: {x} -> {y}");
                }
            }
        }
    }
}
