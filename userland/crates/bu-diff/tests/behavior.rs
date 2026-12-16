use bu_diff::*;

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
