#!/usr/bin/env python3
"""GIVE_DISPLAY to a process that exits meanwhile leaves no dead owner (#2278).

The production `give` (kernel/src/gpu/display.rs) runs against a model of the process table
and the ownership stack. The target exits after `give` looked it up and before the stack has
it, so its exit takes nothing off the stack; the giver must keep the display.
"""
from pathlib import Path
import subprocess
import tempfile

from gt710_gr_live_unwind_test import item

ROOT = Path(__file__).resolve().parents[1]

HARNESS = r'''
#![allow(dead_code)]
use std::cell::RefCell;
const EPERM: i64 = 1; const EINTR: i64 = 4; const ENOMEM: i64 = 12; const EBUSY: i64 = 16; const ENODEV: i64 = 19;
struct Owner { group: u64, pid: u64, mode: u32, last: Option<()> }
#[derive(Default)] struct Display { stack: Vec<Owner>, changing: bool, outstanding: u32, mode: u32 }
#[derive(Default)] struct Core { display: Display }
thread_local! {
    static CORE: RefCell<Core> = RefCell::default();
    static TABLE: RefCell<process::ProcessManager> = RefCell::default();
    static OWNER: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    static EXIT_MEANWHILE: RefCell<bool> = const { RefCell::new(false) };
}
fn with_core<T>(f: impl FnOnce(&mut Core) -> T) -> Option<T> { Some(CORE.with(|c| f(&mut c.borrow_mut()))) }
fn wait_for<T>(_: Option<u64>, _: bool, mut f: impl FnMut(&mut Core) -> Option<T>) -> Result<T, ()> { with_core(|c| f(c)).flatten().ok_or(()) }
/// As production, the top of the stack is published for readers that hold no lock.
fn owner(group: u64) -> bool { OWNER.with(|o| o.get() == group) }
fn publish_owner(c: &mut Core) { OWNER.with(|o| o.set(c.display.stack.last().map_or(0, |o| o.group))); }
struct Transition;
impl Drop for Transition { fn drop(&mut self) { with_core(|c| c.display.changing = false); } }
fn owner_ended(group: u64) { with_core(|c| { c.display.stack.retain(|o| o.group != group); publish_owner(c); }); }
/// The whole exit of process `pid`: its row ends, then its display goes.
fn exit(pid: u64) {
    TABLE.with(|t| t.borrow_mut().0[pid as usize].ended = true);
    owner_ended(pid);
}
mod process {
    #[derive(Clone, Copy, PartialEq)] pub struct ProcessId(u64);
    impl ProcessId { pub fn new(pid: u64) -> Self { Self(pid) } pub fn as_u64(self) -> u64 { self.0 } }
    #[derive(Default)] pub struct Process { pub thread_group_id: Option<u64>, pub ended: bool, pub has_display_ownership: bool }
    impl Process { pub fn is_terminated(&self) -> bool { self.ended } }
    #[derive(Default)] pub struct ProcessManager(pub Vec<Process>);
    impl ProcessManager {
        pub fn get_process(&self, pid: ProcessId) -> Option<&Process> { self.0.get(pid.0 as usize) }
        pub fn get_process_mut(&mut self, pid: ProcessId) -> Option<&mut Process> { self.0.get_mut(pid.0 as usize) }
        pub fn iter_processes(&self) -> impl Iterator<Item = (ProcessId, &Process)> { self.0.iter().enumerate().map(|(i, p)| (ProcessId(i as u64), p)) }
    }
    pub fn with_process_manager<T>(f: impl FnOnce(&mut ProcessManager) -> T) -> Option<T> { Some(crate::TABLE.with(|t| f(&mut t.borrow_mut()))) }
}
mod task { pub mod thread {
    pub fn current_pid_ns() -> First { First }
    /// The giver is in the first PID namespace, whose numbers are the kernel's.
    pub struct First;
    impl First { pub fn process(&self, number: u64) -> crate::process::ProcessId { crate::process::ProcessId::new(number) } }
} }
mod console { pub mod vt {
    pub fn display_owner() -> Option<(u64, u32)> { Some((1, 1)) }
    pub fn take_display_nested(target: u64, _: u32) -> Result<(), i32> {
        if crate::EXIT_MEANWHILE.with(|e| e.take()) { crate::exit(target); }
        Ok(())
    }
} }
mod fs { pub mod devfs { pub mod seat { pub fn revoke_display_of(group: u64) { crate::owner_ended(group); } } } }
// PRODUCTION
fn setup(exits: bool) {
    CORE.with(|c| *c.borrow_mut() = Core::default());
    with_core(|c| { c.display.stack.push(Owner { group: 1, pid: 1, mode: 0, last: None }); publish_owner(c); });
    TABLE.with(|t| t.borrow_mut().0 = (0..3).map(|_| process::Process::default()).collect());
    EXIT_MEANWHILE.with(|e| *e.borrow_mut() = exits);
}
#[test] fn a_live_process_becomes_the_owner_and_its_exit_gives_the_display_back() {
    setup(false);
    assert_eq!(give(1, 2), Ok(()));
    assert!(owner(2) && TABLE.with(|t| t.borrow().0[2].has_display_ownership));
    exit(2);
    assert!(owner(1));
}
#[test] fn a_process_that_exits_meanwhile_does_not_become_the_owner() {
    setup(true);
    assert_eq!((give(1, 2), owner(1)), (Err(3), true), "a dead process owns the display");
}
'''


def main():
    display = (ROOT / 'kernel/src/gpu/display.rs').read_text()
    core = (ROOT / 'kernel/src/gpu/mod.rs').read_text()
    production = '\n'.join((item(core, 'fn group_live('), item(display, 'pub(super) fn give('))).replace('pub(super) ', '')
    with tempfile.TemporaryDirectory(prefix='display-give-') as tmp:
        source, binary = Path(tmp) / 'give.rs', Path(tmp) / 'give'
        source.write_text(HARNESS.replace('// PRODUCTION', production))
        subprocess.run(['rustc', '--edition=2021', '--test', str(source), '-o', str(binary)], cwd=ROOT, check=True)
        subprocess.run([str(binary), '--test-threads=1'], check=True)


if __name__ == '__main__':
    main()
