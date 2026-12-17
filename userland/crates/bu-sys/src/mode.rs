/// File kind and rwx triads, including set-ID and sticky bits.
pub fn mode_string(mode: u32) -> String {
    let mut result = String::with_capacity(10);
    result.push(match mode & 0o170000 {
        0o010000 => 'p',
        0o020000 => 'c',
        0o040000 => 'd',
        0o060000 => 'b',
        0o100000 => '-',
        0o120000 => 'l',
        0o140000 => 's',
        _ => '?',
    });
    for (shift, special, letter) in [(6, 0o4000, 's'), (3, 0o2000, 's'), (0, 0o1000, 't')] {
        let triad = mode >> shift;
        result.push(if triad & 4 != 0 { 'r' } else { '-' });
        result.push(if triad & 2 != 0 { 'w' } else { '-' });
        result.push(match (triad & 1 != 0, mode & special != 0) {
            (true, true) => letter,
            (false, true) => letter.to_ascii_uppercase(),
            (true, false) => 'x',
            (false, false) => '-',
        });
    }
    result
}
