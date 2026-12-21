//! The per-step record format, byte for byte, and the first difference.
//!
//! ```text
//! battery-records 1
//! step 1
//! line 9
//! sort in\n                (the step's bytes, then a newline)
//! status 0
//! stdout 4
//! a\nb\n\n                (LENGTH bytes, then a newline)
//! stderr 0
//! \n
//! file 0644 SHA256 PATH    (a file the step created or changed)
//! dir 0755 PATH
//! link TARGET PATH
//! gone PATH                (a path the step removed)
//! end
//! ```
//!
//! Paths and link targets write bytes outside printable ASCII, and the
//! backslash, as `\xNN`, so every byte survives.
use std::fmt::Write;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    pub line: Vec<u8>,
    pub status: String,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    /// Sorted `file`, `dir`, `link`, and `gone` lines.
    pub files: Vec<String>,
}

pub const MAGIC: &str = "battery-records 1\n";

pub fn escape(bytes: &[u8]) -> String {
    let mut out = String::new();
    for &b in bytes {
        if b.is_ascii_graphic() && b != b'\\' || b == b' ' {
            out.push(b as char);
        } else {
            let _ = write!(out, "\\x{b:02x}");
        }
    }
    out
}

fn blob(out: &mut Vec<u8>, key: &str, bytes: &[u8]) {
    out.extend_from_slice(format!("{key} {}\n", bytes.len()).as_bytes());
    out.extend_from_slice(bytes);
    out.push(b'\n');
}

pub fn write(steps: &[Step]) -> Vec<u8> {
    let mut out = MAGIC.as_bytes().to_vec();
    for (index, step) in steps.iter().enumerate() {
        out.extend_from_slice(format!("step {}\n", index + 1).as_bytes());
        blob(&mut out, "line", &step.line);
        out.extend_from_slice(format!("status {}\n", step.status).as_bytes());
        blob(&mut out, "stdout", &step.stdout);
        blob(&mut out, "stderr", &step.stderr);
        for file in &step.files {
            out.extend_from_slice(file.as_bytes());
            out.push(b'\n');
        }
        out.extend_from_slice(b"end\n");
    }
    out
}

struct Reader<'a>(&'a [u8]);
impl<'a> Reader<'a> {
    fn line(&mut self) -> Result<&'a [u8], String> {
        let end = self.0.iter().position(|&b| b == b'\n').ok_or("truncated records")?;
        let (line, rest) = self.0.split_at(end);
        self.0 = &rest[1..];
        Ok(line)
    }
    fn field(&mut self, key: &str) -> Result<&'a str, String> {
        let line = std::str::from_utf8(self.line()?).map_err(|_| "invalid record line")?;
        line.strip_prefix(key)
            .and_then(|l| l.strip_prefix(' '))
            .ok_or_else(|| format!("expected '{key}', found '{line}'"))
    }
    fn blob(&mut self, key: &str) -> Result<Vec<u8>, String> {
        let len: usize = self.field(key)?.parse().map_err(|_| format!("bad {key} length"))?;
        if self.0.len() <= len || self.0[len] != b'\n' {
            return Err(format!("truncated {key}"));
        }
        let (bytes, rest) = self.0.split_at(len);
        self.0 = &rest[1..];
        Ok(bytes.to_vec())
    }
}

pub fn parse(bytes: &[u8]) -> Result<Vec<Step>, String> {
    let mut r = Reader(bytes.strip_prefix(MAGIC.as_bytes()).ok_or("not a battery record file")?);
    let mut steps = Vec::new();
    while !r.0.is_empty() {
        let number: usize = r.field("step")?.parse().map_err(|_| "bad step number")?;
        if number != steps.len() + 1 {
            return Err(format!("step {number} out of order"));
        }
        let line = r.blob("line")?;
        let status = r.field("status")?.to_owned();
        let stdout = r.blob("stdout")?;
        let stderr = r.blob("stderr")?;
        let mut files = Vec::new();
        loop {
            let entry = std::str::from_utf8(r.line()?).map_err(|_| "invalid file record")?;
            if entry == "end" {
                break;
            }
            files.push(entry.to_owned());
        }
        steps.push(Step { line, status, stdout, stderr, files });
    }
    Ok(steps)
}

/// A line diff of two byte streams: `-` expected, `+` actual, with up to
/// two lines of context, at most LIMIT bytes.
pub fn diff(expected: &[u8], actual: &[u8]) -> String {
    const LIMIT: usize = 4096;
    let result = bu_diff::compare(expected, actual, &bu_diff::Options::default());
    let old = result.lines(true);
    let new = result.lines(false);
    let mut out = String::new();
    let show = |out: &mut String, sign: char, line: &[u8]| {
        let (body, newline) = match line.strip_suffix(b"\n") {
            Some(body) => (body, ""),
            None => (line, "\n\\ No newline at end"),
        };
        let _ = writeln!(out, "{sign}{}{newline}", escape(body));
    };
    for (a, b) in result.edits() {
        let _ = writeln!(out, "@@ -{} +{} @@", a.start + 1, b.start + 1);
        for line in &old[a.start.saturating_sub(2)..a.start] {
            show(&mut out, ' ', line);
        }
        for line in &old[a.clone()] {
            show(&mut out, '-', line);
        }
        for line in &new[b.clone()] {
            show(&mut out, '+', line);
        }
        for line in old.iter().skip(a.end).take(2) {
            show(&mut out, ' ', line);
        }
        if out.len() > LIMIT {
            let mut end = LIMIT;
            while !out.is_char_boundary(end) {
                end -= 1;
            }
            out.truncate(end);
            out.push_str("\n[diff truncated]\n");
            break;
        }
    }
    out
}

/// The first step that differs, which field, and a diff of it.
#[derive(Debug, PartialEq, Eq)]
pub struct Difference {
    pub step: usize,
    pub line: Vec<u8>,
    pub field: &'static str,
    pub diff: String,
}

pub fn first_difference(expected: &[Step], actual: &[Step]) -> Option<Difference> {
    differences(expected, actual).into_iter().next()
}

/// Every step that differs, in order. Later steps read earlier outputs, so
/// only the first is certain to be its own fault.
pub fn differences(expected: &[Step], actual: &[Step]) -> Vec<Difference> {
    let mut all = Vec::new();
    let count = expected.len().max(actual.len());
    for index in 0..count {
        let (e, a) = match (expected.get(index), actual.get(index)) {
            (Some(e), Some(a)) => (e, a),
            (e, a) => {
                let present = e.or(a).expect("one side has the step");
                all.push(Difference {
                    step: index + 1,
                    line: present.line.clone(),
                    field: "step",
                    diff: if e.is_some() { "missing from the run\n" } else { "not in the goldens\n" }.into(),
                });
                continue;
            }
        };
        let text = |files: &[String]| files.iter().map(|f| format!("{f}\n")).collect::<String>();
        // Name the first field that differs, and show every one that does.
        let fields: [(&'static str, bool, String); 5] = [
            ("line", e.line != a.line, diff(&e.line, &a.line)),
            ("status", e.status != a.status, format!("-{}\n+{}\n", e.status, a.status)),
            ("stdout", e.stdout != a.stdout, diff(&e.stdout, &a.stdout)),
            ("stderr", e.stderr != a.stderr, diff(&e.stderr, &a.stderr)),
            ("files", e.files != a.files, diff(text(&e.files).as_bytes(), text(&a.files).as_bytes())),
        ];
        let differing: Vec<_> = fields.into_iter().filter(|(_, differs, _)| *differs).collect();
        if let Some((field, _, _)) = differing.first() {
            let diff = differing
                .iter()
                .map(|(name, _, diff)| format!("{name}:\n{diff}"))
                .collect();
            all.push(Difference { step: index + 1, line: e.line.clone(), field, diff });
        }
    }
    all
}

#[cfg(test)]
mod tests {
    use super::*;

    fn step(out: &[u8]) -> Step {
        Step {
            line: b"cat a".to_vec(),
            status: "0".into(),
            stdout: out.to_vec(),
            stderr: b"\xff\n".to_vec(),
            files: vec!["file 0644 00 a\\x0a".into(), "gone b".into()],
        }
    }

    #[test]
    fn records_round_trip_every_byte() {
        let steps = vec![step(b"x\ny\n"), step(b"no newline\nend\n\n")];
        let bytes = write(&steps);
        assert_eq!(parse(&bytes).unwrap(), steps);
        assert!(parse(&bytes[..bytes.len() - 3]).is_err());
        assert_eq!(escape(b"a b\\\n\xff"), "a b\\x5c\\x0a\\xff");
    }

    #[test]
    fn the_first_difference_names_the_step_and_field() {
        let expected = vec![step(b"a\n"), step(b"one\ntwo\nthree\n")];
        let mut actual = expected.clone();
        actual[1].stdout = b"one\nTWO\nthree\n".to_vec();
        let found = first_difference(&expected, &actual).unwrap();
        assert_eq!((found.step, found.field), (2, "stdout"));
        assert_eq!(found.diff, "stdout:\n@@ -2 +2 @@\n one\n-two\n+TWO\n three\n");
        actual.truncate(1);
        assert_eq!(first_difference(&expected, &actual).unwrap().field, "step");
        assert_eq!(first_difference(&expected, &expected), None);
    }
}
