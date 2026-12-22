//! How bwm tells bsession that the user logged out: it exits with this status.
//! bwm's other exits are 0 (SIGTERM) and 1 (a failure), after which bsession
//! restarts it.
pub const LOGOUT: i32 = 10;
