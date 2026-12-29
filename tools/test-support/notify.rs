//! `fs::notify` of a machine where nothing is watched (inotify(7)).
#![allow(dead_code)]

#[path = "../../kernel/src/fs/notify/rules.rs"]
pub mod rules;

pub struct Place;

pub fn wanted(_events: u32) -> bool {
    false
}

pub fn named(_mount: usize, _ino: u64, _name: Option<&crate::fs::vfs::held_names::HeldName>, _event: u32) {}

pub fn closed(_place: &Place, _writes: bool) {}

pub fn unmounted(_mount: Option<usize>, _user: Option<u64>) {}
