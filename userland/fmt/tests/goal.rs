use std::io::Write;
use std::process::{Command, Stdio};

#[test]
fn ordinary_sentence_breaks_do_not_outweigh_the_goal() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_fmt"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(
            b"\
The dog walked down the garden path and stopped near the gate.  Two cats ran past the gate and \
disappeared behind the house.  The dog followed the cats across the lawn and into the trees.\n",
        )
        .unwrap();
    let result = child.wait_with_output().unwrap();
    assert!(result.status.success());
    assert_eq!(
        String::from_utf8(result.stdout).unwrap(),
        "\
The dog walked down the garden path and stopped near the gate.  Two cats
ran past the gate and disappeared behind the house.  The dog followed
the cats across the lawn and into the trees.
"
    );
}
