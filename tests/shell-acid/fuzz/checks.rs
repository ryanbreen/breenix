use super::*;
use grammar::{form, leaf};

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
        assert_eq!(judge(&reference, &changed, &reference), Verdict::Skip);
        assert_eq!(judge(&changed, &reference, &reference), Verdict::Skip);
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
            "printf abc\n" => Verdict::Skip,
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
