//! The unit files of systemd in Breenix's init: what they say, what follows from them, and what init tells of them.
//!
//! This crate has no part in the system. It reads the files of units, and everything else goes through
//! `manager::Machine`, which init has for the machine and the tests have as a game. The settings and the words are
//! those of systemd's manual; units-files(5) says what holds in Breenix and what does not.
#![forbid(unsafe_code)]
pub mod calendar;
pub mod command;
pub mod load;
pub mod manager;
pub mod names;
pub mod request;
pub mod service;
pub mod show;
pub mod span;
pub mod trigger;
pub mod unit;
