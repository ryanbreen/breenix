use std::io::Write;
use std::process::{Command, Stdio};

fn index(args: &[&str], input: &[u8]) -> String {
    let mut child = Command::new(env!("CARGO_BIN_EXE_ptx"))
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(input).unwrap();
    let result = child.wait_with_output().unwrap();
    assert!(result.status.success());
    String::from_utf8(result.stdout).unwrap()
}

#[test]
fn wrapped_context_marks_clipped_words() {
    let text = index(&["-A"], b"The cat sat on the mat and looked at the dog.\n");
    assert!(text
        .lines()
        .any(|line| line
            == ":1:    on the mat and looked at the   dog.                     /cat sat"));
    let text = index(
        &[],
        b"aa bb cc dd ee ff gg hh ii jj kk ll mm nn oo pp qq rr ss tt uu vv ww xx yy zz\n",
    );
    assert!(text
        .lines()
        .nth(1)
        .unwrap()
        .starts_with("   mm nn oo pp qq rr ss tt/ "));
}

#[test]
fn right_reference_follows_the_full_gap() {
    let text = index(
        &["-A", "-R"],
        b"The quick brown fox\njumps over the lazy dog\n",
    );
    assert_eq!(
        text.lines().nth(2).unwrap(),
        "    brown fox jumps over the lazy   dog                        The quick   :2"
    );
}
