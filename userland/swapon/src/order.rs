//! The order of strverscmp(3), in which -T takes the files of a directory.
use std::cmp::Ordering;

fn digits(text: &[u8]) -> &[u8] {
    &text[..text.iter().take_while(|b| b.is_ascii_digit()).count()]
}

/// Compare two names byte by byte, but for the first number that differs. A
/// number with a leading zero is the digits after a decimal point, and any
/// other is a whole number: 000, 00, 01, 010, 09, 0, 1, 9, 10.
pub fn versions(a: &[u8], b: &[u8]) -> Ordering {
    let same = a.iter().zip(b).take_while(|(a, b)| a == b).count();
    // The number that holds the first difference may start before it.
    let start = same - a[..same].iter().rev().take_while(|b| b.is_ascii_digit()).count();
    let (x, y) = (digits(&a[start..]), digits(&b[start..]));
    if x.is_empty() || y.is_empty() || x == y {
        return a.cmp(b);
    }
    let zeros = |number: &[u8]| number.iter().take_while(|&&b| b == b'0').count();
    let (left, right) = (zeros(x), zeros(y));
    if left == 0 && right == 0 {
        return x.len().cmp(&y.len()).then_with(|| x.cmp(y));
    }
    // More zeros make a smaller fraction, and zeros alone are the last of
    // those that start with as many.
    let (x, y) = (&x[left..], &y[right..]);
    right.cmp(&left).then_with(|| x.is_empty().cmp(&y.is_empty())).then_with(|| x.cmp(y))
}

#[cfg(test)]
#[test]
fn numbers_sort_as_the_manual_lists_them() {
    let sorted = ["000", "00", "01", "010", "09", "0", "1", "9", "10"];
    for (i, a) in sorted.iter().enumerate() {
        for (j, b) in sorted.iter().enumerate() {
            assert_eq!(versions(a.as_bytes(), b.as_bytes()), i.cmp(&j), "{a} {b}");
        }
    }
    let mut names = ["b.fstab", "a10.fstab", "a9.fstab", "a.fstab", "B.fstab"];
    names.sort_by(|a, b| versions(a.as_bytes(), b.as_bytes()));
    assert_eq!(names, ["B.fstab", "a.fstab", "a9.fstab", "a10.fstab", "b.fstab"]);
}
