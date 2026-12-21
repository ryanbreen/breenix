#[path = "../userspace/programs/src/bterm/tab_close.rs"]
mod tab_close;

use tab_close::{closes_on_exit, selection_after_close};

/// Close each exited tab the way bterm's main loop does, highest index first.
/// Returns the tab count and selection left while the window stays open.
fn close_exited(count: usize, selected: usize, show_exit: &[bool], exited: &[usize]) -> Option<(usize, usize)> {
    let (mut count, mut selected) = (count, selected);
    let mut closing: Vec<usize> = exited.iter().copied().filter(|&i| closes_on_exit(show_exit[i])).collect();
    closing.sort_unstable();
    for &index in closing.iter().rev() {
        selected = selection_after_close(count, selected, index)?;
        count -= 1;
    }
    Some((count, selected))
}

#[test]
fn exited_shell_tabs_close_and_exit_row_tabs_stay() {
    // A shell tab closes; a show_exit tab keeps its exit row and stays open.
    assert!(closes_on_exit(false));
    assert!(!closes_on_exit(true));

    // The selected tab exits: the tab to its right takes its place, or the new last tab.
    assert_eq!(close_exited(3, 1, &[false; 3], &[1]), Some((2, 1)));
    assert_eq!(close_exited(3, 2, &[false; 3], &[2]), Some((2, 1)));
    // A tab left of the selection exits: the same tab stays selected at its new index.
    assert_eq!(close_exited(3, 2, &[false; 3], &[0]), Some((2, 1)));
    // A tab right of the selection exits: the selection is unchanged.
    assert_eq!(close_exited(3, 0, &[false; 3], &[2]), Some((2, 0)));
    // Two tabs exit in one pass around the selected one.
    assert_eq!(close_exited(4, 2, &[false; 4], &[0, 3]), Some((2, 1)));
    // The exec tab ran its command and stays; the shell tab beside it closes.
    assert_eq!(close_exited(2, 1, &[true, false], &[0, 1]), Some((1, 0)));
    // A lone exec tab that exits stays open with its exit row.
    assert_eq!(close_exited(1, 0, &[true], &[0]), Some((1, 0)));

    // The last tab closing ends the window, whether it exits alone or with others.
    assert_eq!(close_exited(1, 0, &[false], &[0]), None);
    assert_eq!(close_exited(2, 0, &[false; 2], &[0, 1]), None);
    assert_eq!(selection_after_close(1, 0, 0), None);
}
