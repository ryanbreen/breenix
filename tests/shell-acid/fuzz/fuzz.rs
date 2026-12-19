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
use std::process::{Command, ExitCode, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

const DEFAULT: u64 = 100;
const LIMIT: Duration = Duration::from_secs(2);

#[derive(Default, Debug, PartialEq, Eq)]
struct Record {
    out: Vec<u8>,
    err: Vec<u8>,
    code: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Verdict {
    Pass,
    Skip([bool; 3]),
    Fail([bool; 3]),
    Timeout,
}

fn differences(a: &Record, b: &Record) -> [bool; 3] {
    [a.out != b.out, a.err != b.err, a.code != b.code]
}

fn judge(dash: &Record, bash: &Record, psh: &Record) -> Verdict {
    if dash != bash {
        Verdict::Skip(differences(dash, bash))
    } else if dash == psh {
        Verdict::Pass
    } else {
        Verdict::Fail(differences(dash, psh))
    }
}

fn run(cmd: &mut Command, source: &str, limit: Duration) -> Option<Record> {
    // The driver runs serially. Recreate the directory for each shell,
    // including each shrink attempt, and refuse a pre-existing directory.
    let dir = std::env::temp_dir().join(format!("shell-acid-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    fs::write(dir.join("case.test"), source).unwrap();
    let child = cmd
        .current_dir(&dir)
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env_clear()
        .env("LC_ALL", "C")
        .env("PATH", "/usr/bin:/bin")
        .arg("case.test")
        .spawn()
        .unwrap();
    // Include descendants holding either pipe open in the deadline.
    let group = child.id() as i32;
    let (done, result) = mpsc::channel();
    let waiter = std::thread::spawn(move || done.send(child.wait_with_output()).unwrap());
    let output = match result.recv_timeout(limit) {
        Ok(output) => Some(output.unwrap()),
        Err(mpsc::RecvTimeoutError::Timeout) => {
            // The group may already be gone if the deadline raced exit.
            if let Err(error) = bu_sys::process::kill(-group, bu_sys::signal::SIGKILL) {
                assert_eq!(error.raw_os_error(), Some(bu_sys::errno::ESRCH));
            }
            result.recv().unwrap().unwrap();
            None
        }
        Err(error) => panic!("shell waiter failed: {error}"),
    };
    waiter.join().unwrap();
    fs::remove_dir_all(dir).unwrap();
    output.map(|output| Record {
        out: output.stdout,
        err: output.stderr,
        // A signal cannot match a normal shell exit, even exit 128 + signal.
        code: output.status.code().unwrap_or(-1),
    })
}

fn observe(source: &str) -> (Verdict, Record) {
    let dash = run(&mut Command::new("/bin/dash"), source, LIMIT).expect("dash timed out");
    let bash =
        run(Command::new("/bin/bash").arg("--posix"), source, LIMIT).expect("bash timed out");
    let psh = run(Command::new("/psh").arg0("sh"), source, LIMIT);
    for reference in [&dash, &bash] {
        // The grammar does not request these statuses. Catch broken scripts
        // or a broken image before they can be mistaken for reference data.
        assert!(
            !matches!(reference.code, -1 | 2 | 126 | 127),
            "{source}\n{reference:?}"
        );
    }
    let verdict = match psh {
        Some(actual) => judge(&dash, &bash, &actual),
        None if dash != bash => Verdict::Skip(differences(&dash, &bash)),
        None => Verdict::Timeout,
    };
    (verdict, dash)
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

fn case_name(script: &str) -> String {
    let mut hash = bu_hash::new("sha256", None).unwrap();
    hash.update(script.as_bytes());
    hash.finish()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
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
    let mut skipped = Vec::new();
    let mut timed_out = Vec::new();
    let mut differences = Vec::new();
    let mut failing = 0;
    let mut cases = BTreeMap::new();
    for seed in 0..count {
        let tree = generate(seed);
        let source = tree.script();
        let (verdict, expected) = observe(&source);
        if let Verdict::Skip(channels) | Verdict::Fail(channels) = verdict {
            let streams = ["stdout", "stderr", "status"]
                .into_iter()
                .zip(channels)
                .filter_map(|(name, differs)| differs.then_some(name))
                .collect::<Vec<_>>();
            differences.push(format!("\"{seed}\":{streams:?}"));
        }
        match verdict {
            Verdict::Pass => (),
            Verdict::Skip(_) => skipped.push(seed),
            Verdict::Fail(_) | Verdict::Timeout => {
                if verdict == Verdict::Timeout {
                    timed_out.push(seed);
                    differences.push(format!("\"{seed}\":[\"status\"]"));
                }
                failing += 1;
                let (minimal, reference) = shrink(tree, verdict, expected, observe);
                let name = case_name(&minimal);
                save(Path::new("/cases"), &name, &minimal, &reference);
                cases.entry(name).or_insert_with(Vec::new).push(seed);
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
        .iter()
        .map(|(name, seeds)| format!("\"{name}\":{seeds:?}"))
        .collect::<Vec<_>>()
        .join(",");
    println!(
        "{{\"run\":{count},\"skipped\":{},\"skipped_seeds\":{skipped:?},\"failing\":{failing},\"timed_out_seeds\":{timed_out:?},\"cases\":{{{groups}}},\"differences\":{{{}}}}}",
        skipped.len(), differences.join(",")
    );
    if failing == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}
