//! Differential runner inside the pinned bcapture image.
#![forbid(unsafe_code)]
#[cfg(test)]
mod checks;
mod grammar;

use grammar::{generate, Form};
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, ExitCode};
use std::time::Instant;

const DEFAULT: u64 = 100;

#[derive(Default, Debug, PartialEq, Eq)]
struct Record {
    out: Vec<u8>,
    err: Vec<u8>,
    code: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Verdict {
    Pass,
    Skip,
    Fail([bool; 3]),
}

fn judge(dash: &Record, bash: &Record, psh: &Record) -> Verdict {
    if dash != bash {
        Verdict::Skip
    } else if dash == psh {
        Verdict::Pass
    } else {
        Verdict::Fail([
            dash.out != psh.out,
            dash.err != psh.err,
            dash.code != psh.code,
        ])
    }
}

fn run(cmd: &mut Command) -> Record {
    let output = cmd
        .env_clear()
        .env("LC_ALL", "C")
        .env("PATH", "/usr/bin:/bin")
        .arg("case.test")
        .output()
        .unwrap();
    Record {
        out: output.stdout,
        err: output.stderr,
        // A signal cannot match a normal shell exit, even exit 128 + signal.
        code: output.status.code().unwrap_or(-1),
    }
}

fn observe(source: &str) -> (Verdict, Record) {
    fs::write("case.test", source).unwrap();
    let dash = run(&mut Command::new("/bin/dash"));
    let bash = run(Command::new("/bin/bash").arg("--posix"));
    let psh = run(Command::new("/psh").arg0("sh"));
    for reference in [&dash, &bash] {
        // The grammar does not request these statuses. Catch broken scripts
        // or a broken image before they can be mistaken for reference data.
        assert!(
            !matches!(reference.code, -1 | 2 | 126 | 127),
            "{source}\n{reference:?}"
        );
    }
    (judge(&dash, &bash, &psh), dash)
}

// At the fixed point no shorter single grammar reduction reproduces the
// discrepancy on the same channels with both references in agreement.
fn shrink(
    mut tree: Form,
    target: Verdict,
    mut expected: Record,
    mut check: impl FnMut(&str) -> (Verdict, Record),
) -> (String, Record) {
    let mut source = tree.script();
    let mut seen = HashSet::new();
    loop {
        let mut candidates: Vec<_> = tree
            .candidates()
            .into_iter()
            .map(|candidate| (candidate.script(), candidate))
            .filter(|(s, _)| s.len() < source.len())
            .collect();
        candidates.sort_by_key(|(s, _)| s.len());
        let mut changed = false;
        for (s, next) in candidates {
            if !seen.insert(s.clone()) {
                continue;
            }
            let (result, record) = check(&s);
            if result == target {
                tree = next;
                source = s;
                expected = record;
                changed = true;
                break;
            }
        }
        if !changed {
            return (source, expected);
        }
    }
}

fn save(dir: &Path, name: &str, script: &str, expected: &Record) {
    let code = if expected.code == 0 {
        String::new()
    } else {
        format!("{}\n", expected.code)
    };
    let test = dir.join(format!("{name}.test"));
    let exists = test.try_exists().unwrap();
    for (suffix, bytes) in [
        ("out", expected.out.as_slice()),
        ("err", &expected.err),
        ("ec", code.as_bytes()),
        ("test", script.as_bytes()),
    ] {
        let path = test.with_extension(suffix);
        if path.try_exists().unwrap() {
            assert_eq!(fs::read(&path).unwrap(), bytes, "conflicting {path:?}");
        } else if !bytes.is_empty() {
            assert!(!exists, "missing {path:?}");
            fs::write(path, bytes).unwrap();
        }
    }
}

fn main() -> ExitCode {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let count = match args.as_slice() {
        [] => DEFAULT,
        [flag, n] if flag == "--seeds" => n.to_str().and_then(|s| s.parse().ok()).unwrap_or(0),
        _ => 0,
    };
    if count == 0 {
        eprintln!("usage: run.sh [--seeds COUNT]  (positive, default {DEFAULT})");
        return ExitCode::from(2);
    }

    let start = Instant::now();
    let mut skipped = 0;
    let mut failing = 0;
    let mut cases = BTreeMap::new();
    for seed in 0..count {
        let tree = generate(seed);
        let source = tree.script();
        let (verdict, expected) = observe(&source);
        match verdict {
            Verdict::Pass => (),
            Verdict::Skip => skipped += 1,
            Verdict::Fail(_) => {
                failing += 1;
                let (minimal, reference) = shrink(tree, verdict, expected, observe);
                let (name, seeds) = cases
                    .entry(minimal.clone())
                    .or_insert_with(|| (format!("seed-{seed}"), Vec::new()));
                save(Path::new("/cases"), name, &minimal, &reference);
                seeds.push(seed);
            }
        }
        if seed + 1 == DEFAULT {
            eprintln!(
                "First {DEFAULT} seeds in {:.3}s",
                start.elapsed().as_secs_f64()
            );
        }
    }
    let groups = cases
        .values()
        .map(|(name, seeds)| format!("\"{name}\":{seeds:?}"))
        .collect::<Vec<_>>()
        .join(",");
    println!(
        "{{\"run\":{count},\"skipped\":{skipped},\"failing\":{failing},\"cases\":{{{groups}}}}}"
    );
    if failing == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}
