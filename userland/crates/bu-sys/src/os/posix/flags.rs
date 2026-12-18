//! Host terminal constants exposed under the command-facing names.
#[cfg(target_os = "linux")]
pub use crate::os::abi::{BAUD, CREAD, CSIZE, PARENB, RATES};
pub use crate::os::abi::{
    CONTROL, DISABLED, INPUT, LOCAL, OUTPUT, O_NOCTTY, TAB_BITS, TCSADRAIN, TCSAFLUSH, TCSANOW,
};

pub mod cc {
    #[cfg(target_os = "linux")]
    pub use crate::os::abi::{NCCS, VSWTC};
    #[cfg(any(target_os = "macos", target_os = "freebsd"))]
    pub use crate::os::abi::{VDSUSP, VSTATUS};
    // The owned record includes a zero-filled tail beyond the native slots.
    #[cfg(any(target_os = "macos", target_os = "freebsd"))]
    pub const NCCS: usize = 32;
    pub use crate::os::abi::{
        VDISCARD, VEOF, VEOL, VEOL2, VERASE, VINTR, VKILL, VLNEXT, VMIN, VQUIT, VREPRINT, VSTART,
        VSTOP, VSUSP, VTIME, VWERASE,
    };
}
pub mod iflag {
    pub use crate::os::abi::{BRKINT, ICRNL, IGNBRK, IGNCR, INLCR, ISTRIP, IXON};
}
pub mod oflag {
    pub use crate::os::abi::{ONLCR, OPOST};
}
pub mod lflag {
    pub use crate::os::abi::{ECHO, ECHOE, ECHOK, ECHONL, ICANON, IEXTEN, ISIG, NOFLSH, TOSTOP};
}
