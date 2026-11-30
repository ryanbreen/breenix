//! A targeted boot-test run's selection: the comma-separated registry test
//! names a kernel is built with in `BREENIX_BOOT_TESTS_ONLY` (rulings DEV-102
//! and DEV-104(3)). Plain `core` code, so `tests/boot_test_selection.rs`
//! includes this file and checks it on the host.

/// Whether `list` names `name`, as a whole entry with its spaces trimmed.
pub fn selects(list: &str, name: &str) -> bool {
    list.split(',').any(|entry| entry.trim() == name)
}

/// The first entry of `list` that `known` does not accept as a test name,
/// an empty entry included. The executor fails the run on it.
pub fn first_unmatched(list: &str, known: impl Fn(&str) -> bool) -> Option<&str> {
    list.split(',').map(str::trim).find(|entry| !known(entry))
}
