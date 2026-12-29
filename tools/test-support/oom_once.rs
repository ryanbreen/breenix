//! `memory::oom` for a test in which nobody waits for memory: a step is made once, and
//! its error stands.
#![allow(dead_code)]

pub fn with_memory<T, E>(mut step: impl FnMut() -> Result<T, E>) -> Result<T, E> {
    step()
}

pub fn before_another_look(error: i32) -> Result<(), i32> {
    Err(error)
}

pub fn only_once() {}

pub fn note_changed() {}
