//! What the manual-page tools share: finding hierarchies (manpath(5)),
//! reading pages, their NAME sections and character sets, and the index that
//! mandb writes and apropos, whatis, accessdb, catman, and man read.
#![forbid(unsafe_code)]

pub mod command;
pub mod config;
pub mod encoding;
pub mod index;
pub mod name;
pub mod page;
pub mod search;
pub mod soelim;
pub mod update;
pub mod whatis;
