//! A user and a group, as the kernel knows them.
//!
//! An ID that a program passes or reads belongs to the program's user
//! namespace, and is a plain `u32`. The kernel keeps a `Kuid` or a `Kgid`: the
//! ID in the first user namespace, one number for one user whoever asks. The
//! two meet only in `process::user_ns` (`UserNs::user`, `UserNs::group`,
//! `UserNs::uid`, and `UserNs::gid`), so a place that forgets the namespace does
//! not compile. A filesystem's own records are the one exception: they hold the
//! first namespace's numbers (`stored`, `number`).

/// A user of the first user namespace. It is not plain data, so it cannot be
/// copied to a program's memory untranslated.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(transparent)]
pub struct Kuid(u32);

/// A group of the first user namespace.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(transparent)]
pub struct Kgid(u32);

macro_rules! kernel_id {
    ($name:ident) => {
        impl $name {
            /// The first user namespace's ID 0.
            pub const ROOT: Self = Self(0);

            /// The ID that a record of the first user namespace holds: an inode on
            /// a disk, a file's group in the code of a virtual filesystem, or a
            /// setting that only that namespace may change. Never a number
            /// that a system call was given.
            pub const fn stored(number: u32) -> Self {
                Self(number)
            }

            /// The number for such a record, and for the kernel's own messages.
            /// Never one that a program reads.
            pub const fn number(self) -> u32 {
                self.0
            }
        }

        /// A test may name an ID by its number.
        #[cfg(test)]
        impl PartialEq<u32> for $name {
            fn eq(&self, number: &u32) -> bool {
                self.0 == *number
            }
        }

        impl core::fmt::Debug for $name {
            fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
                write!(f, "{}", self.0)
            }
        }
    };
}

kernel_id!(Kuid);
kernel_id!(Kgid);
