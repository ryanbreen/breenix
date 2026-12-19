//! Exercise buffering with deterministic sink behavior.
#![forbid(unsafe_code)]
use std::io::{self, Write};
use std::process::ExitCode;

#[derive(Default)]
struct Short(Vec<u8>);
impl Write for Short {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let n = bytes.len().min(2);
        self.0.extend_from_slice(&bytes[..n]);
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
fn main() -> ExitCode {
    match std::env::args_os()
        .nth(1)
        .as_deref()
        .and_then(|s| s.to_str())
    {
        Some("short") => {
            let mut sink = Short::default();
            bu_io::buffered(&mut sink, |w| w.write_all(b"abcdef")).unwrap();
            assert_eq!(sink.0, b"abcdef");
        }
        Some("broken") => {
            let (reader, writer) = io::pipe().unwrap();
            drop(reader);
            let err = bu_io::buffered(writer, |w| w.write_all(b"x")).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::BrokenPipe);
            return ExitCode::FAILURE;
        }
        _ => bu_io::stdout(bu_io::copy_stdin).unwrap(),
    }
    ExitCode::SUCCESS
}
