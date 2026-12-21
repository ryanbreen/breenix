//! The case runner that btest (on the guest) and breplay (on a host) share:
//! golden comparison, the daemon client, network peers, scratch directories,
//! screen rendering, and the PTY driver.
pub mod compare;
pub mod daemon;
pub mod peer;
pub mod process_fixture;
pub mod scratch;
pub mod screen;
pub mod terminal;
