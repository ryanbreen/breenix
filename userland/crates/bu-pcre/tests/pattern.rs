use bu_pcre::{Error, Regex};

#[test]
fn bounded_repeats_reach_late_delimiters() {
    let hex = "0123456789abcdef".repeat(4096);
    let mail = format!("{hex} @ user@example.com");
    let sum = format!("{hex} : {}:", "ab".repeat(32));
    let mut failures = Vec::new();
    for (pattern, text, want) in [
        (r"([\w.+-]{1,64})@([\w.-]+)", &mail, 65_539..65_555),
        (r"\w[\w.+-]{0,63}@[\w.-]+", &mail, 65_539..65_555),
        (r"(?<![.])[\w.+-]{1,64}@[\w.-]+", &mail, 65_539..65_555),
        (r"[\w.+-]{1,64}+@[\w.-]+", &mail, 65_539..65_555),
        (r"[\w.+-]{1,64}@[\w.-]+|root@", &mail, 65_539..65_555),
        ("([0-9a-f]{32,64}):", &sum, 65_539..65_604),
        ("(?:[0-9a-f]{32,64}):", &sum, 65_539..65_604),
        ("([0-9a-f]{64}):", &sum, 65_539..65_604),
        ("[0-9a-f]{32,64}+:", &sum, 65_539..65_604),
        ("(?:[0-9a-f]{2}){16,32}:", &sum, 65_539..65_604),
        ("(?:sha256:)?[0-9a-f]{32,64}:", &sum, 65_539..65_604),
    ] {
        let got = Regex::new(pattern).unwrap().find(text);
        if got != Ok(Some(want)) {
            failures.push((pattern, got));
        }
    }
    assert!(failures.is_empty(), "{failures:?}");
    let miss = format!("{hex} @ ");
    assert_eq!(
        Regex::new(r"[\w.+-]{0,64}@").unwrap().find(&miss),
        Ok(Some(65_537..65_538))
    );
    assert_eq!(
        Regex::new("([0-9a-f]{32,64}):")
            .unwrap()
            .find(&format!("{hex} : x")),
        Ok(None)
    );
    for pattern in [r"[\w.+-]{0,64}@[\w.-]+", r"([\w.+-]{1,64})@([\w.-]+)"] {
        assert_eq!(Regex::new(pattern).unwrap().find(&miss), Ok(None));
    }
}

#[test]
fn counted_prefix_preserves_exit_order_and_byte_offsets() {
    for (pattern, text, offset, want) in [
        ("π{2,3}π", "ππππ", 0, 0..8),
        ("π{2,3}?π", "ππππ", 0, 0..6),
        ("π{2,3}π", "πππ", 0, 0..6),
        (r"[πa]{2,3}(.)\1", "xπaπabb", 1, 3..9),
        (r"a{2,4}\Kb", "a ab aab", 0, 7..8),
    ] {
        assert_eq!(
            Regex::new(pattern).unwrap().find_at(text, offset),
            Ok(Some(want)),
            "{pattern}"
        );
    }
}

#[test]
fn grouped_repeats_share_failed_suffixes() {
    let word = "a".repeat(65_536);
    let miss = format!("{word} :");
    let prose = "so the server sent an error ".repeat(2400);
    for (pattern, text) in [
        (r"(\w+):", &miss),
        (r"(?:(\w+)):", &miss),
        ("(.*)foo", &prose),
    ] {
        assert_eq!(
            Regex::new(pattern).unwrap().find(text),
            Ok(None),
            "{pattern}"
        );
    }
    let later = format!("{miss} a:");
    assert_eq!(
        Regex::new(r"(\w+):").unwrap().find(&later),
        Ok(Some(later.len() - 2..later.len()))
    );
}

#[test]
fn search_skips_preserve_later_matches() {
    assert_eq!(Regex::new(r"\G.:").unwrap().find_at("xx🙂:", 1), Ok(None));
    for (pattern, text, offset, want) in [
        ("x:|.{2}:", "x🙂🙂:", 1, 1..10),
        ("a:", "x🙂a:", 1, 5..7),
        (".*foo", "π\nxfoo", 0, 3..7),
        ("(?s).*foo", "π\nxfoo", 2, 2..7),
        ("(?i)a+k", "!AAK", 0, 1..6),
        ("a*foo|b", "bfoo", 0, 0..1),
        // Failure in one group must not prune another at the same offset.
        ("(a+)x|(a+)y", "aay", 0, 0..3),
        // Both starts reach b* at the same position with different captures.
        (r"(a+)b*\1$", "aaabaa", 0, 1..6),
        (r"\w+:", "abc : def:", 0, 6..10),
    ] {
        assert_eq!(
            Regex::new(pattern).unwrap().find_at(text, offset),
            Ok(Some(want)),
            "{pattern}"
        );
    }
}

#[test]
fn budget_covers_search_assertions_and_empty_repeats() {
    for (pattern, subject) in [
        ("(a+)+$", "aaaaaaaaaaaaaaaaaaaa!"),
        ("(?=(a+)+$)", "aaaaaaaaaaaaaaaaaaaa!"),
        ("z", &"a".repeat(300)),
        ("(?:){500}", ""),
    ] {
        assert_eq!(
            Regex::new(pattern).unwrap().find_with_limit(subject, 100),
            Err(Error::Limit)
        );
    }
    assert_eq!(Regex::new("(?:a?)*b").unwrap().find("ab"), Ok(Some(0..2)));
}

#[test]
fn reject_invalid_patterns() {
    for p in [
        r"(?<=a+)b",
        r"(?<=\R)x",
        "[z-a]",
        "(a",
        r"\2(a)",
        "a{4,2}",
        "(?<a>x)(?<a>y)",
        "a*?+",
        r"(?=\K)",
    ] {
        assert!(Regex::new(p).is_err(), "{p}");
    }
}

#[test]
fn captures_and_assertions_restore_state() {
    for (p, text, want) in [
        ("ab", "xab", Some(1..3)),
        // pcre2pattern, Repetition and Lookbehind assertions.
        (r"(a|(b))+\2", "abab", Some(0..4)),
        (r"(?<=colour|color)", "color", Some(5..5)),
        (r"(?<=colour|color)", "colour", Some(6..6)),
        (r"(?:(a)b|a)\1", "aa", None),
        (r"(a|ab)\1", "abab", Some(0..4)),
        (r"(?<=π{2})(?<!x)β", "ππβ", Some(4..6)),
        (r"(?<=ab|π)x", "πx", Some(2..3)),
        (r"(?i:é)(?-i:X)", "ÉxÉX", Some(3..6)),
        (r"\A\R\n", "\r\n", None),
        (r"(?x)\Qa b\E+ # comment", "a bb", Some(0..4)),
        (r"(?<n>ab)\g{n}", "abab", Some(0..4)),
        (r"\A\H\V\D\B\w\z", "xyaz", Some(0..4)),
        (r"(?<!a)b", "ab b", Some(3..4)),
    ] {
        assert_eq!(Regex::new(p).unwrap().find(text), Ok(want), "{p}");
    }
}

#[test]
fn caseless_matches_use_simple_fold_equivalence() {
    for (pattern, text, matches) in [
        ("(?i)^[A-Z]+$", "Straße", false),
        ("(?i)[A-Z]", "ﬁ", false),
        ("(?i)[a-z]", "İ", false),
        ("(?i)i", "ı", false),
        ("(?i)[A-Z]", "K", true),
        ("(?i)[a-z]", "ſ", true),
        ("(?i)ϑ", "ϴ", true),
        (r"(?i)(ß)\1", "ßẞ", true),
        ("(?i)ﬅ", "ﬆ", true),
    ] {
        let want = matches.then_some(0..text.len());
        assert_eq!(
            Regex::new(pattern).unwrap().find(text),
            Ok(want),
            "{pattern} {text}"
        );
    }
}

#[test]
fn punctuation_includes_connectors_and_only_latin1_symbols() {
    let re = Regex::new("[[:punct:]]+").unwrap();
    let prefix = "€→😀\u{301}";
    let text = format!("{prefix}+£‿。");
    assert_eq!(re.find(&text), Ok(Some(prefix.len()..text.len())));
    assert_eq!(Regex::new(r"\w+").unwrap().find("!‿"), Ok(Some(1..4)));
}
