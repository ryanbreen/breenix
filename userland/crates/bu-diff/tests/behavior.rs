use bu_diff::*;

#[test]
fn moved_block_keeps_the_longer_run() {
    for (n, moved, speed_large_files) in [
        (312, 156, false),
        (600, 200, false),
        (10_000, 2500, false),
        (106, 53, true),
    ] {
        let mut rows: Vec<_> = (1..=n).map(|i| format!("{i}\n")).collect();
        let old = rows.concat();
        rows.rotate_left(moved);
        let options = Options {
            speed_large_files,
            ..Default::default()
        };
        let new = rows.concat();
        let diff = compare(old.as_bytes(), new.as_bytes(), &options);
        assert_eq!(diff.distance(), 2 * moved, "moving {moved} of {n}");
    }
}

#[test]
fn inserted_block_preserves_unchanged_lines() {
    let body = |tag: &str, n: usize| -> Vec<String> {
        (0..n)
            .map(|i| match i % 8 {
                3 | 5 => format!("    common_{}();\n", i % 37),
                6 => "    }\n".into(),
                7 => "}\n".into(),
                _ => format!("    {tag}{i}();\n"),
            })
            .collect()
    };
    for (rows, inserted) in [
        (450, 3000),
        (200, 3000),
        (120, 1000),
        (200, 1000),
        (80, 400),
    ] {
        let old = body("old", rows);
        let mut new = old.clone();
        new.splice(64..64, body("new", inserted));
        new.insert(new.len() - 1, "}\n".into());
        let (a, b) = (old.concat(), new.concat());
        for speed_large_files in [false, true] {
            let options = Options {
                speed_large_files,
                ..Default::default()
            };
            for (from, to) in [(&a, &b), (&b, &a)] {
                assert_eq!(
                    compare(from.as_bytes(), to.as_bytes(), &options).distance(),
                    inserted + 1,
                    "{rows} rows, {inserted} inserted, fast={speed_large_files}"
                );
            }
        }
    }
}

#[test]
fn minimal_overrides_the_large_file_cutoff() {
    // Swapping the outer blocks makes the center row a tempting split.
    // A shortest script keeps the longer block instead.
    let left = "left\n".repeat(150);
    let right = "right\n".repeat(200);
    let a = format!("{left}center\n{right}");
    let b = format!("{right}center\n{left}");
    for (minimal, speed_large_files) in [(false, false), (true, true), (false, true)] {
        let options = Options {
            minimal,
            speed_large_files,
            ..Default::default()
        };
        let d = compare(a.as_bytes(), b.as_bytes(), &options);
        if minimal || !speed_large_files {
            assert_eq!(d.distance(), 302);
        } else {
            let patch = d.render(Format::Unified(3), [b"a", b"b"], false).unwrap();
            assert!(patch.split(|&c| c == b'\n').any(|line| line == b" center"));
            assert_eq!(
                apply(a.as_bytes(), &patch, PatchOptions::default())
                    .unwrap()
                    .bytes,
                b.as_bytes()
            );
        }
    }
}

#[test]
fn newline_in_whitespace_modes() {
    for space in [Space::Changes, Space::All, Space::Exact] {
        let options = Options {
            space,
            ..Default::default()
        };
        assert_eq!(
            compare(b"a", b"a\n", &options).different(),
            space == Space::Exact
        );
    }
}

#[test]
fn ignored_deletion_before_visible_change() {
    let options = Options {
        ignore: Some(&|s| s.starts_with(b"#")),
        ..Default::default()
    };
    let d = compare(
        b"u17\n#x6\n#x6\nu18\n\nu20\n",
        b"u17\nu18\nu19\nu20\n",
        &options,
    );
    for format in [Format::Unified(1), Format::Context(1)] {
        let patch = d.render(format, [b"a", b"b"], false).unwrap();
        assert_eq!(
            apply(
                b"u17\n#x6\n#x6\nu18\n\nu20\n",
                &patch,
                PatchOptions::default()
            )
            .unwrap()
            .bytes,
            b"u17\nu18\nu19\nu20\n"
        );
    }
}

#[test]
fn fuzz_past_eof() {
    let delta = b"@@ -2,7 +2,7 @@\n b\n c\n d\n-e\n+E\n f\n g\n h\n";
    for fuzz in [1, 2] {
        let len = 16 - 2 * fuzz;
        let src = &b"a\nb\nc\nd\ne\nf\ng\nh\n"[..len];
        let result = apply(src, delta, PatchOptions::default()).unwrap();
        assert_eq!(result.bytes, &b"a\nb\nc\nd\nE\nf\ng\nh\n"[..len]);
        assert_eq!(result.hunks[0].fuzz, fuzz);
        assert!(apply(
            src,
            delta,
            PatchOptions {
                fuzz: fuzz - 1,
                reverse: false
            }
        )
        .is_err());
    }
}

#[test]
fn asymmetric_context_away_from_start() {
    let src = b"a\nb\nc\nd\ne\nf\ng\nh\ni\nj\n";
    let delta = b"@@ -5,3 +5,4 @@\n+new\n e\n f\n g\n";
    let result = apply(
        src,
        delta,
        PatchOptions {
            reverse: false,
            fuzz: 0,
        },
    )
    .unwrap();
    assert_eq!(result.bytes, b"a\nb\nc\nd\nnew\ne\nf\ng\nh\ni\nj\n");
}

#[test]
fn unmarked_context() {
    for delta in [
        &b"@@ -1,4 +1,4 @@\n a\n\n-c\n+C\n d\n"[..],
        b"***************\n*** 1,4 ****\n  a\n\n! c\n  d\n--- 1,4 ----\n  a\n\n! C\n  d\n",
    ] {
        let result = apply(b"a\n\nc\nd\n", delta, PatchOptions::default()).unwrap();
        assert_eq!(result.bytes, b"a\n\nC\nd\n");
    }
    let delta = b"@@ -1,2 +1,2 @@\n\tindent\n-c\n+C\n";
    assert_eq!(
        apply(b"\tindent\nc\n", delta, PatchOptions::default())
            .unwrap()
            .bytes,
        b"\tindent\nC\n"
    );
}

#[test]
fn patch_envelope() {
    for delta in [
        &b"From abc\nSubject: edit\n\ndiff --git a/a b/a\nold mode 100644\nnew mode 100755\n--- a/a\n+++ b/a\n@@ -1 +1 @@\n-a\n+b\n-- \n2.45.1\n\n"[..],
        b"Index: a\r\n--- a\r\n+++ b\r\n@@ -1 +1 @@\r\n-a\r\n+b\r\n",
    ] {
        assert_eq!(apply(b"a\n", delta, PatchOptions::default()).unwrap().bytes, b"b\n");
    }
    let delta = b"@@ -1 +1 @@\n-a\r\n+b\r\n";
    assert_eq!(
        apply(b"a\r\n", delta, PatchOptions::default())
            .unwrap()
            .bytes,
        b"b\r\n"
    );
    for tail in ["@@ broken\n", "--- other\n+++ file\n", "+extra\n"] {
        let malformed = format!("@@ -1 +1 @@\n-a\n+b\n{tail}");
        assert_eq!(
            apply(b"a\n", malformed.as_bytes(), PatchOptions::default()).unwrap_err(),
            PatchError::Malformed
        );
    }
}

#[test]
fn ambiguous_insertion_joins_deletion() {
    let a = b"c\ne\n#y\n#y\nd\ne\na\n#y\n#x\n";
    let b = b"c\nc\ne\n#y\n#y\nd\ne\na\n#y\n#y\n";
    let d = compare(a, b, &Options::default());
    let output = d.render(Format::Normal, [b"a", b"b"], false).unwrap();
    assert_eq!(
        String::from_utf8(output).unwrap(),
        "1a2\n> c\n9c10\n< #x\n---\n> #y\n"
    );
}

#[test]
fn merge_places_each_change() {
    use Outcome::{AlreadyApplied, Conflict, Merged as Placed};
    let swap = "@@ -1,5 +1,5 @@\n a\n-b\n+B\n c\n-d\n+D\n e\n";
    let grow = "@@ -1,5 +1,8 @@\n a\n b\n-x\n+1\n+2\n+3\n+4\n c\n d\n";
    let append = "@@ -1,2 +1,3 @@\n a\n b\n+new\n";
    let last = "@@ -1,3 +1,3 @@\n a\n b\n-c\n+C\n";
    let delete = "@@ -1,3 +1,2 @@\n a\n-b\n c\n";
    for (source, delta, expected, outcomes) in [
        (
            "a\nB\nc\nd\ne\n",
            swap,
            "a\nB\nc\nD\ne\n",
            vec![AlreadyApplied(2), Placed(4)],
        ),
        // The old text does not occur, so the hunk keeps its stated place.
        (
            "z\n",
            delete,
            "<<<<<<<\nz\n=======\na\nc\n>>>>>>>\n",
            vec![Conflict(1, 6)],
        ),
        // The same context further down must not swallow the conflict.
        (
            "a\nX\nc\nq\na\nc\n",
            delete,
            "a\n<<<<<<<\nX\n=======\n>>>>>>>\nc\nq\na\nc\n",
            vec![Conflict(2, 5)],
        ),
        (
            "a\nb\n1\n2\n3\n4\nc\nd\n",
            grow,
            "a\nb\n1\n2\n3\n4\nc\nd\n",
            vec![AlreadyApplied(3)],
        ),
        (
            "a\nb\nnew\n",
            append,
            "a\nb\nnew\n",
            vec![AlreadyApplied(3)],
        ),
        (
            "a\nb\nX\n",
            append,
            "a\nb\n<<<<<<<\nX\n=======\nnew\n>>>>>>>\n",
            vec![Conflict(3, 7)],
        ),
        (
            "a\nb\nX",
            last,
            "a\nb\n<<<<<<<\nX\n=======\nC\n>>>>>>>\n",
            vec![Conflict(3, 7)],
        ),
    ] {
        let merged = merge(source.as_bytes(), delta.as_bytes(), false, false, false).unwrap();
        assert_eq!(String::from_utf8(merged.bytes).unwrap(), expected);
        assert_eq!(merged.hunks, [outcomes]);
    }
}
