/// A newly attached semantic reader needs a commit even with an idle grid.
pub(super) fn needed(
    dirty: bool,
    event_count: usize,
    font_changed: bool,
    first_frame: bool,
    reader_attached: bool,
) -> bool {
    dirty || event_count != 0 || font_changed || first_frame || reader_attached
}
