//! macOS values needed by the archive extractor.

// utimensat(2), AT_SYMLINK_NOFOLLOW. The archive extractor's value is
// probed on macOS 27.0.1 by nofollow_updates_the_link_only.
pub(crate) const AT_SYMLINK_NOFOLLOW: i32 = 0x20;
