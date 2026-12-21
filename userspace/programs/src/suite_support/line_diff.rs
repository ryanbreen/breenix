//! The first line where two byte outputs differ, for a case's diagnostic.

/// The 1-based number of the first line where `actual` and `expected`
/// differ, with each side's line there (absent past that side's end); equal
/// inputs have no such line. Lines are split at each newline, keeping
/// the piece after the last one, so a missing or extra final newline is a
/// differing line too.
pub(super) fn first_difference<'a>(actual: &'a [u8], expected: &'a [u8])
    -> Option<(usize, Option<&'a [u8]>, Option<&'a [u8]>)>
{
    let got: Vec<&[u8]> = actual.split(|&byte| byte == b'\n').collect();
    let want: Vec<&[u8]> = expected.split(|&byte| byte == b'\n').collect();
    (0..got.len().max(want.len()))
        .find(|&index| got.get(index) != want.get(index))
        .map(|index| (index + 1, got.get(index).copied(), want.get(index).copied()))
}
