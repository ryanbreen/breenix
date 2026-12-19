use super::*;
use grammar::{form, leaf};

#[test]
fn file_round_trips_backquotes_and_self_signals_are_reachable() {
    let mut missing = vec![
        ">data",
        ">>data",
        ">|data",
        "<data",
        "<>data",
        "`printf",
        "kill -s USR1",
        "kill -s USR2",
    ];
    for seed in 0..600 {
        let script = generate(seed).script();
        missing.retain(|part| !script.contains(part));
        if script.contains("kill -s") {
            for candidate in
                std::iter::once(script).chain(generate(seed).candidates().iter().map(Form::script))
            {
                if let Some((before, after)) = candidate.split_once("kill -s ") {
                    let signal = after.split_whitespace().next().unwrap();
                    assert!(before.contains(&format!("' {signal}\n")), "{candidate}");
                    assert!(!before.lines().any(|line| line == "("), "{candidate}");
                    assert!(
                        after.starts_with(&format!("{signal} \"$$\"")),
                        "{candidate}"
                    );
                }
            }
        }
    }
    assert!(missing.is_empty(), "{missing:?}");
}

#[test]
fn subshell_in_command_substitution_cannot_start_arithmetic() {
    for seed in (6..3000).step_by(12) {
        let source = generate(seed).script();
        assert!(!source.contains("$((exit"), "seed {seed}\n{source}");
    }
}

fn sample() -> Record {
    Record {
        out: vec![0xff, 10],
        err: vec![0x80],
        code: 7,
    }
}

#[test]
fn timeout_is_distinct_from_exit_and_the_next_run_starts_clean() {
    // Run this test as a stand-in shell. The driver supplies case.test.
    if std::env::args().any(|arg| arg == "case.test") {
        let source = fs::read("case.test").unwrap();
        if Path::new("data").exists() {
            std::process::exit(3);
        }
        fs::write("data", b"leftover").unwrap();
        if source == b"block" {
            loop {
                std::thread::park();
            }
        }
        std::process::exit(124);
    }
    let shell = || {
        let mut child = Command::new(std::env::current_exe().unwrap());
        child.args(["--exact", std::thread::current().name().unwrap()]);
        child
    };
    assert_eq!(run(&mut shell(), "block", Duration::from_millis(200)), None);
    for source in ["first", "second"] {
        assert_eq!(run(&mut shell(), source, LIMIT).unwrap().code, 124);
    }
}

#[test]
fn different_reductions_of_one_seed_coexist() {
    let first = case_name(":\n");
    let second = case_name("false\n");
    assert_ne!(first, second);
    assert_eq!(first, case_name(":\n"));
    let dir = std::env::temp_dir().join(format!("reduced-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    save(&dir, &first, ":\n", &Record::default());
    save(
        &dir,
        &second,
        "false\n",
        &Record {
            code: 1,
            ..Record::default()
        },
    );
    save(&dir, &first, ":\n", &Record::default());
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 3);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn agreement_is_byte_exact_on_all_three_channels() {
    let reference = sample();
    assert_eq!(judge(&reference, &reference, &reference), Verdict::Pass);
    for (changed, channels) in [
        (
            Record {
                out: vec![0xfe, 10],
                ..sample()
            },
            [true, false, false],
        ),
        (
            Record {
                err: vec![],
                ..sample()
            },
            [false, true, false],
        ),
        (
            Record {
                code: 0,
                ..sample()
            },
            [false, false, true],
        ),
    ] {
        assert_eq!(
            judge(&reference, &reference, &changed),
            Verdict::Fail(channels)
        );
        assert_eq!(
            judge(&reference, &changed, &reference),
            Verdict::Skip(channels)
        );
        assert_eq!(
            judge(&changed, &reference, &reference),
            Verdict::Skip(channels)
        );
    }
}

#[test]
fn reduction_revisits_outer_forms_and_saves_the_final_consensus() {
    let script = form(
        "( ~0 )",
        &["~0"],
        vec![leaf("printf abc", &["printf a", ":"])],
    );
    let fail = Verdict::Fail([true, false, false]);
    let (minimal, expected) = shrink(script, fail, sample(), |source| {
        let verdict = match source {
            "printf abc\n" => Verdict::Skip([true, false, false]),
            ":\n" | "( : )\n" => Verdict::Fail([false, false, true]),
            _ => fail,
        };
        (
            verdict,
            Record {
                out: source.as_bytes().to_vec(),
                ..sample()
            },
        )
    });
    assert_eq!(minimal, "printf a\n");
    assert_eq!(expected.out, minimal.as_bytes());
    let dir = std::env::temp_dir().join(format!("acid-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    save(&dir, "case", &minimal, &expected);
    assert_eq!(
        std::fs::read(dir.join("case.test")).unwrap(),
        minimal.as_bytes()
    );
    assert_eq!(std::fs::read(dir.join("case.out")).unwrap(), expected.out);
    assert_eq!(std::fs::read(dir.join("case.err")).unwrap(), [0x80]);
    assert_eq!(std::fs::read(dir.join("case.ec")).unwrap(), b"7\n");
    save(&dir, "silent", ":\n", &Record::default());
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 5);
    std::fs::remove_dir_all(dir).unwrap();
}
