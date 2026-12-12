/// Send records on the evidence path, independently of stdout and the controlling VT.
pub(super) fn emit(line: &str) {
    use std::io::Write;
    if let Ok(mut evidence) = std::fs::OpenOptions::new().write(true).open("/dev/screen-evidence") {
        let _ = evidence.write_all(std::format!("\n{line}\n").as_bytes());
    }
}
