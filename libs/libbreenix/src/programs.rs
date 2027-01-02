//! How new a machine's programs have to be for its kernel. Both are built with this number. The kernel gives its
//! own in `/proc/sys/kernel/breenix_programs`, and init, which has that of the programs, says so when that is smaller.

/// Raised by one each time that `programs` in kernel/Cargo.toml names a later commit.
pub const PROGRAMS: u32 = 1;
