//! Remove these names in PU2-5.
use crate::{Access, OpenFlags};

#[deprecated(note = "use Status")]
pub type Stat = crate::Status;
#[deprecated(note = "use FsStatus")]
pub type Statfs = crate::FsStatus;
#[deprecated(note = "use OpenFlags::DIRECTORY")]
pub const O_DIRECTORY: u32 = OpenFlags::DIRECTORY;
#[deprecated(note = "use OpenFlags::NOFOLLOW")]
pub const O_NOFOLLOW: u32 = OpenFlags::NOFOLLOW;
#[deprecated(note = "use OpenFlags::NONBLOCK")]
pub const O_NONBLOCK: u32 = OpenFlags::NONBLOCK;
#[deprecated(note = "use Access::READ")]
pub const R_OK: u32 = Access::READ;
#[deprecated(note = "use Access::WRITE")]
pub const W_OK: u32 = Access::WRITE;
#[deprecated(note = "use Access::EXECUTE")]
pub const X_OK: u32 = Access::EXECUTE;
