//! battery: run a Breenix Wonderland integration battery, record or compare
//! each step, and time the run (rulings DEV-583 and DEV-585).
#![forbid(unsafe_code)]
pub mod coverage;
pub mod record;
pub mod run;
pub mod script;

use bu_case::json::Json;
use bu_opt::{Arg::*, Spec};
use script::Script;
use std::{
    ffi::OsString,
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::ExitCode,
    time::Duration,
};

const NAME: &str = "battery";
const HELP: &str = "\
Usage: battery [OPTION]... BATTERY WORK_ROOT
   or: battery --check BATTERY
   or: battery --coverage=INVENTORY BATTERY...
Run BATTERY/battery.sh one step at a time in a new directory under WORK_ROOT,
and compare each step with BATTERY/golden/records. With --coverage, print the
(command, option) pairs the batteries use, counted against INVENTORY.

  -p, --path=PATH          the steps' PATH, which selects the commands under test
      --sh=SHELL           run each step as SHELL -c STEP (default: sh in PATH)
      --fixtured=PROGRAM   the fixture server, for a battery with a fixture
                           (default: fixtured in PATH)
      --reference-path=PATH  also run with this PATH, alternating; the battery
                           fails when the candidate's median time is over
                           1.2 times the reference's
      --reference-sh=SHELL   the step interpreter for --reference-path
  -n, --runs=N             run N times and report the median time (default 1,
                           or 5 with --reference-path)
  -r, --record=DIR         write DIR/records and DIR/final.out instead of
                           comparing; every run must record the same bytes
      --step-limit=SECONDS stop a step after SECONDS (default 60)
      --check              only check the header block against the steps
      --coverage=INVENTORY print the coverage table of every BATTERY, whose
                           headers must match their steps
      --json               print the result as one JSON object
  -k, --keep               keep WORK_ROOT
      --help               display this help and exit
      --version            output version information and exit

Exit status is 0 when every run matches the goldens, 1 when a step differs
or the time ratio is over 1.2, and 2 for a setup error.
";

/// The most the candidate's median time may be, as a multiple of the
/// reference's (ruling DEV-583(4)).
pub const TIME_BOUND: f64 = 1.2;
/// Timed runs of each side when a reference is given and --runs is not.
const GATED_RUNS: usize = 5;

/// The candidate's median time over the reference's, and whether it is
/// within TIME_BOUND.
pub fn timing(candidate: &[u128], reference: &[u128]) -> (f64, bool) {
    let (ours, theirs) = (median(candidate), median(reference));
    let ratio = match (ours, theirs) {
        (0, 0) => 1.0,
        (_, 0) => f64::INFINITY,
        _ => ours as f64 / theirs as f64,
    };
    (ratio, ratio <= TIME_BOUND)
}

fn find(path: &OsString, name: &str) -> Option<PathBuf> {
    std::env::split_paths(path)
        .map(|dir| dir.join(name))
        .find(|p| p.is_file())
}

fn median(values: &[u128]) -> u128 {
    let mut v = values.to_vec();
    v.sort_unstable();
    match v.len() {
        0 => 0,
        n => (v[(n - 1) / 2] + v[n / 2]) / 2,
    }
}

struct Side {
    label: &'static str,
    setup: run::Setup,
    walls: Vec<u128>,
    difference: Option<record::Difference>,
    /// Each differing step and field, from the first run that differs.
    differing: Vec<(usize, &'static str)>,
    first: Option<Vec<record::Step>>,
}

fn difference_json(d: &Option<record::Difference>) -> Json {
    match d {
        None => Json::Null,
        Some(d) => Json::object([
            ("step", Json::number(d.step)),
            ("line", String::from_utf8_lossy(&d.line).into_owned().into()),
            ("field", d.field.into()),
            ("diff", d.diff.clone().into()),
        ]),
    }
}

pub fn main(args: impl IntoIterator<Item = OsString>) -> ExitCode {
    let diag = bu_diag::Diagnostics(NAME);
    let args: Vec<OsString> = args.into_iter().skip(1).collect();
    let specs = [
        Spec::new("path", Some('p'), Required),
        Spec::new("sh", None, Required),
        Spec::new("fixtured", None, Required),
        Spec::new("reference-path", None, Required),
        Spec::new("reference-sh", None, Required),
        Spec::new("runs", Some('n'), Required),
        Spec::new("record", Some('r'), Required),
        Spec::new("step-limit", None, Required),
        Spec::new("check", None, Flag),
        Spec::new("coverage", None, Required),
        Spec::new("json", None, Flag),
        Spec::new("keep", Some('k'), Flag),
        Spec::new("help", None, Flag),
        Spec::new("version", None, Flag),
    ];
    let parsed = match bu_opt::getopt_long(&specs, &args) {
        Ok(parsed) => parsed,
        Err(e) => return diag.usage(e, 2),
    };
    let mut path = None;
    let mut sh = None;
    let mut fixtured = None;
    let mut reference: Option<OsString> = None;
    let mut reference_sh = None;
    let mut runs: Option<usize> = None;
    let mut record_dir = None;
    let mut limit = Duration::from_secs(60);
    let (mut check, mut json, mut keep) = (false, false, false);
    let mut inventory = None;
    for opt in &parsed.options {
        let value = opt.value.map(|v| v.to_owned()).unwrap_or_default();
        let number = || value.to_str().and_then(|s| s.parse::<u64>().ok()).filter(|&n| n > 0);
        match opt.name {
            "help" => return diag.help(HELP, 0),
            "version" => return diag.version(env!("CARGO_PKG_VERSION"), 0),
            "path" => path = Some(value),
            "sh" => sh = Some(PathBuf::from(value)),
            "fixtured" => fixtured = Some(PathBuf::from(value)),
            "reference-path" => reference = Some(value),
            "reference-sh" => reference_sh = Some(PathBuf::from(value)),
            "record" => record_dir = Some(PathBuf::from(value)),
            "check" => check = true,
            "coverage" => inventory = Some(PathBuf::from(value)),
            "json" => json = true,
            "keep" => keep = true,
            "runs" => match number() {
                Some(n) => runs = Some(n as usize),
                None => return diag.usage("--runs needs a positive count", 2),
            },
            _ => match number() {
                Some(n) => limit = Duration::from_secs(n),
                None => return diag.usage("--step-limit needs a positive count of seconds", 2),
            },
        }
    }
    let battery = match parsed.operands.first() {
        Some(dir) => Path::new(dir).to_path_buf(),
        None => return diag.usage("missing battery directory", 2),
    };
    let load = |battery: &Path| -> Result<Script, (String, u8)> {
        let script = Script::load(battery).map_err(|e| (e, 2))?;
        // A step the runner refuses is a setup error, not a difference.
        let derived = script.derived().map_err(|e| (e, 2))?;
        if let Err(e) = script.compare(&derived) {
            return Err((format!("{e}\nthe steps call for:\n{}", Script::header_for(&derived)), 1));
        }
        Ok(script)
    };
    if let Some(inventory) = inventory {
        let text = match fs::read_to_string(&inventory) {
            Ok(text) => text,
            Err(e) => return diag.error(format_args!("{}: {e}", inventory.display()), 2),
        };
        let mut scripts = Vec::new();
        for dir in &parsed.operands {
            match load(Path::new(dir)) {
                Ok(script) => scripts.push(script),
                Err((e, code)) => return diag.error(e, code),
            }
        }
        return match coverage::table(&text, &scripts) {
            Ok(table) => diag.help(&table, 0),
            Err(e) => diag.error(e, 2),
        };
    }
    let script = match load(&battery) {
        Ok(script) => script,
        Err((e, code)) => return diag.error(e, code),
    };
    if check {
        if parsed.operands.len() != 1 {
            return diag.usage("--check takes only BATTERY", 2);
        }
        return diag.help(&format!("{}: header matches {} steps\n", script.name, script.steps.len()), 0);
    }
    let [_, root] = parsed.operands.as_slice() else {
        return diag.usage("expected BATTERY and WORK_ROOT", 2);
    };
    let Some(path) = path else {
        return diag.usage("--path is required", 2);
    };
    if record_dir.is_some() && reference.is_some() {
        return diag.usage("--record and --reference-path exclude each other", 2);
    }
    // With a reference, the time bound is part of the verdict, taken over
    // the median of five runs of each side unless --runs says otherwise.
    let runs = runs.unwrap_or(if reference.is_some() { GATED_RUNS } else { 1 });
    let mut sides = Vec::new();
    for (label, path, sh) in [("candidate", Some(path), sh), ("reference", reference, reference_sh)] {
        let Some(path) = path else { continue };
        let Some(sh) = sh.or_else(|| find(&path, "sh")) else {
            return diag.usage(format_args!("no sh in the {label} PATH; give --sh"), 2);
        };
        let fixtured = fixtured.clone().or_else(|| find(&path, "fixtured"));
        sides.push(Side {
            label,
            setup: run::Setup { path, sh, fixtured, step_limit: limit },
            walls: Vec::new(),
            difference: None,
            differing: Vec::new(),
            first: None,
        });
    }
    let goldens = if record_dir.is_none() {
        match fs::read(battery.join("golden/records"))
            .map_err(|e| e.to_string())
            .and_then(|b| record::parse(&b))
        {
            Ok(steps) => Some(steps),
            Err(e) => return diag.error(format_args!("{}: {e}", battery.join("golden/records").display()), 2),
        }
    } else {
        None
    };
    let root = Path::new(root);
    if let Err(e) = fs::create_dir(root) {
        return diag.error(format_args!("{}: {e}", root.display()), 2);
    }
    bu_sys::replace_umask(0o022);
    let mut failed = None;
    'runs: for index in 0..runs {
        for side in &mut sides {
            let dir = root.join(format!("{}-{}", side.label, index + 1));
            let outcome = match run::run(&battery, &script, &side.setup, &dir) {
                Ok(outcome) => outcome,
                Err(e) => {
                    failed = Some(format!("{} run {}: {e}", side.label, index + 1));
                    break 'runs;
                }
            };
            side.walls.push(outcome.elapsed.as_micros());
            if let Some(goldens) = &goldens {
                if side.difference.is_none() {
                    let all = record::differences(goldens, &outcome.steps);
                    side.differing = all.iter().map(|d| (d.step, d.field)).collect();
                    side.difference = all.into_iter().next();
                }
            } else if let Some(first) = &side.first {
                if let Some(d) = record::first_difference(first, &outcome.steps) {
                    failed = Some(format!(
                        "run {} differs from run 1 at step {} ({}); rewrite the step:\n{}",
                        index + 1,
                        d.step,
                        d.field,
                        d.diff
                    ));
                    break 'runs;
                }
            }
            if side.first.is_none() {
                side.first = Some(outcome.steps);
            }
        }
    }
    if !keep {
        let _ = fs::remove_dir_all(root);
    }
    if let Some(e) = failed {
        return diag.error(e, 2);
    }
    if let Some(dir) = record_dir {
        let steps = sides[0].first.take().unwrap_or_default();
        let final_out = steps.last().map(|s| s.stdout.clone()).unwrap_or_default();
        let written = fs::create_dir_all(&dir)
            .and_then(|()| fs::write(dir.join("records"), record::write(&steps)))
            .and_then(|()| fs::write(dir.join("final.out"), final_out));
        if let Err(e) = written {
            return diag.error(format_args!("{}: {e}", dir.display()), 2);
        }
    }
    let outputs_pass = sides.iter().all(|s| s.difference.is_none());
    let time = match sides.as_slice() {
        [ours, theirs] => Some(timing(&ours.walls, &theirs.walls)),
        _ => None,
    };
    let time_pass = time.is_none_or(|(_, within)| within);
    let pass = outputs_pass && time_pass;
    let verdict = |ok: bool| Json::from(if ok { "pass" } else { "fail" });
    let report = if json {
        let mut fields = vec![
            ("battery".to_string(), Json::from(script.name.as_str())),
            ("steps".to_string(), Json::number(script.steps.len())),
            ("result".to_string(), verdict(pass)),
            ("outputs".to_string(), verdict(outputs_pass)),
        ];
        if let Some((ratio, within)) = time {
            fields.push(("timing".into(), verdict(within)));
            let ratio = if ratio.is_finite() { Json::number(format!("{ratio:.3}")) } else { Json::Null };
            fields.push(("ratio".into(), ratio));
            fields.push(("bound".into(), Json::number(TIME_BOUND)));
        }
        for side in &sides {
            fields.push((
                side.label.to_string(),
                Json::object([
                    ("result", Json::from(if side.difference.is_none() { "pass" } else { "fail" })),
                    ("first_difference", difference_json(&side.difference)),
                    (
                        "differing_steps",
                        Json::Array(
                            side.differing
                                .iter()
                                .map(|(step, field)| Json::object([("step", Json::number(step)), ("field", (*field).into())]))
                                .collect(),
                        ),
                    ),
                    ("wall_us", Json::Array(side.walls.iter().map(Json::number).collect())),
                    ("median_us", Json::number(median(&side.walls))),
                ]),
            ));
        }
        format!("{}\n", Json::Object(fields.into_iter().collect()))
    } else {
        let mut text = String::new();
        for side in &sides {
            let times: Vec<String> = side.walls.iter().map(|w| format!("{:.3}", *w as f64 / 1e6)).collect();
            text.push_str(&format!(
                "{} {}: {} ({} steps), median {:.3} s of [{}]\n",
                script.name,
                side.label,
                match (&side.difference, goldens.is_some()) {
                    (_, false) => "recorded",
                    (None, true) => "pass",
                    (Some(_), true) => "FAIL",
                },
                script.steps.len(),
                median(&side.walls) as f64 / 1e6,
                times.join(" ")
            ));
            if let Some(d) = &side.difference {
                text.push_str(&format!(
                    "first difference: step {} ({}): {}\n{}",
                    d.step,
                    d.field,
                    record::escape(&d.line),
                    d.diff
                ));
                let all: Vec<String> = side.differing.iter().map(|(s, f)| format!("{s} ({f})")).collect();
                text.push_str(&format!("{} steps differ: {}\n", all.len(), all.join(", ")));
            }
        }
        match time {
            Some((ratio, true)) => {
                text.push_str(&format!("time ratio (candidate / reference): {ratio:.3}, within {TIME_BOUND}\n"))
            }
            Some((ratio, false)) => text.push_str(&format!(
                "TIME FAIL: time ratio (candidate / reference) {ratio:.3} is over the bound of {TIME_BOUND}\n"
            )),
            None => {}
        }
        text
    };
    let mut out = std::io::stdout().lock();
    if out.write_all(report.as_bytes()).and_then(|()| out.flush()).is_err() {
        return ExitCode::from(2);
    }
    ExitCode::from(if pass { 0 } else { 1 })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The ratio of the medians decides: 1.2 passes, anything over fails, and
    /// one slow outlier among five runs does not.
    #[test]
    fn the_time_bound_compares_medians() {
        let reference = [100, 100, 100, 100, 100];
        assert_eq!(timing(&[110, 90, 500, 110, 100], &reference), (1.1, true));
        assert_eq!(timing(&[120, 120, 120, 100, 100], &reference), (1.2, true));
        assert_eq!(timing(&[121, 121, 121, 100, 100], &reference), (1.21, false));
        assert_eq!(timing(&[1], &[0]), (f64::INFINITY, false));
        assert_eq!(timing(&[0], &[0]), (1.0, true));
    }
}
