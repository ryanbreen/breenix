//! The toolchain suite's scratch mount: whether the filesystem at its path is still
//! the one the suite mounted there.

/// Whether the filesystem at the scratch path is the one this process
/// mounted there: `mounted` is the device the mount reported when this
/// process made it (empty if it made no mount), `at_path` and `parent` the
/// devices of the path and its parent directory now.
pub(super) fn owns_mount(mounted: Option<u64>, at_path: u64, parent: u64) -> bool {
    mounted == Some(at_path) && at_path != parent
}
