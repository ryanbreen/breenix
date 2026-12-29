//! `fs::notify` of a machine where nothing is watched (inotify(7)).
#![allow(dead_code)]

#[path = "../../kernel/src/fs/notify/rules.rs"]
pub mod rules;

pub const ANY: u32 = u32::MAX;

pub struct Place;

/// What a call worked on, which nobody asks for here.
pub struct Acted;

impl Acted {
    pub fn new(_events: u32) -> Self {
        Self
    }

    pub fn on<T>(&mut self, _entry: &T) {}

    pub fn after<R>(&self, result: R, _event: u32) -> R {
        result
    }
}

pub fn transferred<T, R>(_entry: &T, result: R, _event: u32) -> R {
    result
}

pub fn wanted(_events: u32) -> bool {
    false
}

pub fn named(_mount: usize, _ino: u64, _name: Option<&crate::fs::vfs::held_names::HeldName>, _event: u32) {}

pub fn closed(_place: &Place, _writes: bool) {}

pub fn shared<T>(_file: &T, _event: u32) {}

pub fn shared_ended<T>(_object: &T) {}

pub fn shared_linked<T>(_object: &T, _name: &str) {}

pub fn shared_unlinked<T>(_object: T, _name: &str) {}

pub fn shared_renamed<T>(_object: &T, _from: &str, _to: &str, _over: Option<T>) {}

pub fn unmounted(_mount: Option<usize>, _user: Option<u64>) {}
