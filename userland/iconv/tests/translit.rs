// Replays the suite's translit cases. Their inputs hold every character the
// reference transliterates to ASCII in C.UTF-8 or in C, one per line, and
// their goldens are the reference's output, captured with bcapture.
use std::{fs, process::Command};

fn replay(id: &str, locale: &str) {
    let suite = concat!(env!("CARGO_MANIFEST_DIR"), "/suite");
    let got = Command::new(env!("CARGO_BIN_EXE_iconv"))
        .env_clear()
        .env("LC_ALL", locale)
        .env("TZ", "UTC")
        .args(["-f", "UTF-8", "-t", "ASCII//TRANSLIT"])
        .stdin(fs::File::open(format!("{suite}/inputs/{id}.in")).unwrap())
        .output()
        .unwrap();
    let golden = |ext| fs::read(format!("{suite}/golden/{id}.{ext}")).unwrap();
    assert_eq!(got.stderr, golden("err"), "{}", String::from_utf8_lossy(&got.stderr));
    assert_eq!(
        format!("{}\n", got.status.code().unwrap()).into_bytes(),
        golden("status")
    );
    let want = golden("out");
    let differ: Vec<_> = String::from_utf8_lossy(&got.stdout)
        .lines()
        .zip(String::from_utf8_lossy(&want).lines())
        .filter(|(a, b)| a != b)
        .map(|(a, b)| format!("{a:?} (reference {b:?})"))
        .collect();
    assert!(
        differ.is_empty() && got.stdout == want,
        "{} lines differ, first: {:?}",
        differ.len(),
        &differ[..differ.len().min(10)]
    );
}

#[test]
fn transliterates_like_the_reference_in_c_utf8() {
    replay("translit", "C.UTF-8");
}

#[test]
fn transliterates_like_the_reference_in_c() {
    replay("translit-c", "C");
}
