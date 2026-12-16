/// DEV-235 and panic precedence (contract 1.3). Numbers are one-based.
pub(crate) fn record_target(log: usize, foreground: usize, held: u16, panic: bool) -> Option<usize> {
    if panic { return Some(foreground); }
    let target = if log == 0 { foreground } else { log };
    (held & (1 << target) == 0).then_some(target)
}
