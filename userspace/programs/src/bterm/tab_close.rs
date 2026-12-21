//! Which tabs close, which tab is selected afterwards, and when the window goes with them.

/// A tab whose child has exited closes, unless it ran one command and shows that command's exit row.
pub fn closes_on_exit(show_exit: bool) -> bool {
    !show_exit
}

/// The tab selected after the tab at `index` of `count` closes while `selected` is selected.
/// The last tab has no successor: its close ends the window.
///
/// Closing the selected tab selects the tab to its right, or the new last tab; closing
/// another tab keeps the same tab selected at its new index.
pub fn selection_after_close(count: usize, selected: usize, index: usize) -> Option<usize> {
    if count <= 1 {
        return None;
    }
    Some(if index < selected { selected - 1 } else { selected.min(count - 2) })
}
