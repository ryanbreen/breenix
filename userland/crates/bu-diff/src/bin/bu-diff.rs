//! Suite adapter only. No command-line interface is installed.
#![forbid(unsafe_code)]
use bu_diff::{apply, compare, Format, Options, PatchOptions, Space};
use std::{
    env, fs,
    io::{self, Write},
    process::ExitCode,
    time::{Duration, Instant},
};

fn roundtrip(a: &[u8], b: &[u8]) {
    let d = compare(a, b, &Options::default());
    for format in [
        Format::Normal,
        Format::Unified(0),
        Format::Unified(3),
        Format::Context(1),
        Format::Context(3),
    ] {
        let delta = d.render(format, [b"a", b"b"], false).unwrap();
        for (src, dst, reverse) in [(a, b, false), (b, a, true)] {
            let result = apply(src, &delta, PatchOptions { reverse, fuzz: 0 }).unwrap();
            assert_eq!(result.bytes, dst, "{format:?}");
        }
    }
}

fn rules() {
    let insert = b"@@ -1,2 +1,3 @@\n a\n+new\n b\n";
    let placed = apply(b"x\nb\n", insert, PatchOptions::default()).unwrap();
    assert_eq!(placed.bytes, b"x\nnew\nb\n");
    assert_eq!(placed.hunks[0].fuzz, 1);
    roundtrip(b"", b"one\ntwo");
    roundtrip(b"a\nb\nc\nd\n", b"b\nc\ne\nf\n");
    roundtrip(b"x\ny\nz\n", b"x\nz");
    roundtrip(b"one\n2\n3\n4\n5\n6\n7\n8\n", b"one\nx\n2\n3\n4\n5\n6\n8\n");
    let delta = b"@@ -1,3 +1,3 @@\n a\n-b\n+c\n d\n";
    assert!(apply(
        b"x\nb\nd\n",
        delta,
        PatchOptions {
            fuzz: 0,
            reverse: false
        }
    )
    .is_err());
    assert!(apply(b"a\nwrong\nd\n", delta, PatchOptions::default()).is_err());
    assert!(apply(
        b"a\nb\nd\n",
        &delta[..delta.len() - 3],
        PatchOptions::default()
    )
    .is_err());
    assert!(apply(b"", b"@@ -0,0 +1,1 @@\n", PatchOptions::default()).is_err());
    let ed = compare(b"x\n", b".\na\n.\n", &Options::default())
        .render(Format::Ed, [b"", b""], false)
        .unwrap();
    assert_eq!(bu_diff::apply_ed(b"x\n", &ed).unwrap(), b".\na\n.\n");
}

fn myers() {
    // Myers (1986), ABCABBA to CBABAC. Several optimal paths exist.
    let d = compare(
        b"A\nB\nC\nA\nB\nB\nA\n",
        b"C\nB\nA\nB\nA\nC\n",
        &Options {
            minimal: true,
            ..Default::default()
        },
    );
    assert_eq!(d.distance(), 5);
    // Independent insertion/deletion recurrence on short repeated lines.
    let words: Vec<_> = (1..32u32)
        .map(|mut n| {
            let mut v = Vec::new();
            while n > 1 {
                v.extend([b'a' + (n % 2) as u8, b'\n']);
                n /= 2;
            }
            v
        })
        .collect();
    for a in &words {
        for b in &words {
            let mut row: Vec<_> = (0..=b.len() / 2).collect();
            for x in a.chunks(2) {
                let mut diagonal = row[0];
                row[0] += 1;
                for (j, y) in b.chunks(2).enumerate() {
                    let next = if x == y {
                        diagonal
                    } else {
                        1 + row[j].min(row[j + 1])
                    };
                    diagonal = std::mem::replace(&mut row[j + 1], next);
                }
            }
            let diff = compare(a, b, &Options::default());
            assert_eq!(diff.distance(), *row.last().unwrap());
            if a != b {
                let delta = diff
                    .render(Format::Unified(1), [b"a", b"b"], false)
                    .unwrap();
                assert_eq!(apply(a, &delta, PatchOptions::default()).unwrap().bytes, *b);
            }
        }
    }
}

fn large() {
    let mut a = String::new();
    let mut b = String::new();
    for n in 0..30000 {
        let line = format!("record {n}\n");
        a.push_str(&line);
        b.push_str(if n % 1000 == 0 { "changed\n" } else { &line });
    }
    let start = Instant::now();
    let d = compare(
        a.as_bytes(),
        b.as_bytes(),
        &Options {
            speed_large_files: true,
            ..Default::default()
        },
    );
    assert_eq!(d.distance(), 60);
    assert!(start.elapsed() < Duration::from_secs(2));
}

fn dense(n: usize, shuffled: bool, speed_large_files: bool) {
    let mut order: Vec<_> = (0..n).collect();
    let records = |tag: char, ids: &[usize]| {
        ids.iter()
            .map(|i| format!("{tag}{i:06}\n"))
            .collect::<String>()
    };
    let a = records('a', &order);
    let b = if shuffled {
        let mut seed = 42u32;
        for i in (1..n).rev() {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            order.swap(i, seed as usize % (i + 1));
        }
        records('a', &order)
    } else {
        records('b', &order)
    };
    let options = Options {
        speed_large_files,
        ..Default::default()
    };
    let start = Instant::now();
    let d = compare(a.as_bytes(), b.as_bytes(), &options);
    let elapsed = start.elapsed();
    if env::var_os("BU_DIFF_TIMINGS").is_some() {
        eprintln!("{n} shuffled={shuffled} speed={speed_large_files} {elapsed:?}");
    }
    assert!(elapsed < Duration::from_millis((n / 50) as u64));
    if shuffled {
        assert!(d.distance() < 2 * n);
    } else {
        assert_eq!(d.distance(), 2 * n);
    }
    let delta = d.render(Format::Unified(3), [b"a", b"b"], false).unwrap();
    assert_eq!(
        apply(a.as_bytes(), &delta, PatchOptions::default())
            .unwrap()
            .bytes,
        b.as_bytes()
    );
}

fn main() -> ExitCode {
    let args: Vec<_> = env::args().skip(1).collect();
    match args[0].as_str() {
        "myers" => myers(),
        "roundtrip" => rules(),
        "large" => large(),
        "dense" => dense(
            args[1].parse().unwrap(),
            args[2] == "shuffle",
            args[3] == "fast",
        ),
        "-s" => {
            let reverse = args.iter().any(|s| s == "-R");
            let fuzz = if args[1] == "-F" {
                args[2].parse().unwrap()
            } else {
                2
            };
            let src = fs::read(&args[args.len() - 2]).unwrap();
            let result = apply(
                &src,
                &fs::read("delta").unwrap(),
                PatchOptions { reverse, fuzz },
            )
            .unwrap();
            let h = &result.hunks[0];
            assert_eq!(
                (h.offset, h.fuzz),
                if reverse {
                    (0, 0)
                } else if fuzz == 1 {
                    (1, 1)
                } else {
                    (-1, 0)
                }
            );
            io::stdout().write_all(&result.bytes).unwrap();
        }
        _ => {
            let mut options = Options::default();
            let mut format = Format::Normal;
            let mut color = false;
            let mut it = args.iter().map(String::as_str);
            while let Some(arg) = it.next() {
                match arg {
                    "-i" => options.ignore_case = true,
                    "-w" => options.space = Space::All,
                    "-b" => options.space = Space::Changes,
                    "-B" => options.ignore_blank = true,
                    "-I" => {
                        assert_eq!(it.next(), Some("^#"));
                        options.ignore = Some(&|line| line.starts_with(b"#"));
                    }
                    "--strip-trailing-cr" => options.strip_trailing_cr = true,
                    "--minimal" => options.minimal = true,
                    "-u" => format = Format::Unified(3),
                    "-U" => format = Format::Unified(it.next().unwrap().parse().unwrap()),
                    "-C" => format = Format::Context(it.next().unwrap().parse().unwrap()),
                    "-e" => format = Format::Ed,
                    "-y" => format = Format::SideBySide(130),
                    "-W" => format = Format::SideBySide(it.next().unwrap().parse().unwrap()),
                    "--color=always" => color = true,
                    "-L" => {
                        it.next();
                    }
                    "a" | "b" => (),
                    _ => panic!("{arg}"),
                }
            }
            let (a, b) = (fs::read("a").unwrap(), fs::read("b").unwrap());
            let d = compare(&a, &b, &options);
            io::stdout()
                .write_all(&d.render(format, [b"a", b"b"], color).unwrap())
                .unwrap();
            return ExitCode::from(u8::from(d.different()));
        }
    }
    ExitCode::SUCCESS
}
