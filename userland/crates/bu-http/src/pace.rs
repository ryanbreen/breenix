//! A writer that keeps a transfer at or below an average rate.
use std::{
    io::{self, Write},
    thread,
    time::{Duration, Instant},
};

pub struct Paced<W> {
    out: W,
    /// Bytes for each second, or None for no limit.
    rate: Option<u64>,
    /// When the transfer has to end.
    deadline: Option<Instant>,
    start: Instant,
    written: u64,
}
impl<W: Write> Paced<W> {
    pub fn new(out: W, rate: Option<u64>, deadline: Option<Instant>) -> Self {
        Self {
            out,
            rate,
            deadline,
            start: Instant::now(),
            written: 0,
        }
    }
}
impl<W: Write> Write for Paced<W> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        let left = |end: Instant| end.saturating_duration_since(Instant::now());
        if self.deadline.is_some_and(|end| left(end).is_zero()) {
            return Err(io::ErrorKind::TimedOut.into());
        }
        let Some(rate) = self.rate.filter(|rate| *rate > 0) else {
            return self.out.write(data);
        };
        // Small steps keep the pauses short and the rate even.
        let step = usize::try_from(rate / 4).unwrap_or(usize::MAX).max(1);
        let n = self.out.write(&data[..data.len().min(step)])?;
        self.written += n as u64;
        let due =
            Duration::try_from_secs_f64(self.written as f64 / rate as f64).unwrap_or(Duration::MAX);
        let pause = due.saturating_sub(self.start.elapsed());
        thread::sleep(self.deadline.map_or(pause, |end| pause.min(left(end))));
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.out.flush()
    }
}

#[test]
fn rate_and_deadline() {
    let start = Instant::now();
    let mut out = Paced::new(Vec::new(), Some(1000), None);
    out.write_all(&[7; 300]).unwrap();
    assert!(start.elapsed() >= Duration::from_millis(290));
    assert_eq!(out.out, [7; 300]);
    let end = Instant::now() + Duration::from_millis(50);
    let mut late = Paced::new(io::sink(), Some(10), Some(end));
    let error = late.write_all(&[0; 1000]).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::TimedOut);
}
