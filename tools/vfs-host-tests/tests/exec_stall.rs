//! Test control op 7 (DEV-141(2)(2)): a kill delivered to an exec held at
//! the stall point inside its image population frees what that exec took
//! from the kernel heap. The stall slot (`test_control/exec_stall.rs`), the
//! point's call in `file_map::ExecImage::populate`, the population, the exec
//! admission and the loader (`Headers::load_image`) are production code over
//! the production BreenFS. The host stands in for the process ID, for the
//! park a held exec makes (a fixed interleaving: the kill arrives while the
//! exec is held) and for the page table's private pages, as `exec_cache`
//! does. The heap is the kernel heap's share of host allocations: frames and
//! their metadata are counted apart (`HostFrameScope`), by the counting
//! allocator the BreenFS host checks install (`measurement::heap_live`).
use super::exec_cache::{fixture, program, transfer};
use crate::{
    errno::Errno,
    exec_elf::{Headers, ImageTarget},
    breenfs::vfs::measurement::heap_live,
    memory::file_map::{live_host_frames, ExecImage, ProcessPageTable, Protection, Vma},
    permissions::Credentials,
    syscall_errno::EINTR,
    test_control::{exec_stall, HostWait, EXEC_STALL, PID, WAIT},
    vfs::*,
};
use std::sync::{Arc, Mutex};

const USER_END: u64 = 0x7fff_0000_0000;
const EM_X86_64: u16 = 62;

/// One test at a time arms the one slot.
static SLOT: Mutex<()> = Mutex::new(());

/// The new address space of an exec, as the kernel's `KernelImage` holds it.
/// `leak_on_kill` seeds a leak on the kill path: when population fails with
/// EINTR, the exec's population is forgotten instead of dropped, as a kill
/// that discarded the exec without unwinding it would leave it.
struct Target<'a> {
    exec: Option<ExecImage<'a>>,
    table: ProcessPageTable,
    vmas: Vec<Vma>,
    owned: Vec<Box<[u8; 4096]>>,
    leak_on_kill: bool,
}

impl ImageTarget for Target<'_> {
    fn private_page(&mut self, _: u64, _: u32) -> Result<*mut u8, Errno> {
        let mut page = Box::new([0u8; 4096]);
        let ptr = page.as_mut_ptr();
        self.owned.push(page);
        Ok(ptr)
    }
    fn sync(&mut self, _: *mut u8, _: usize) {}
    fn cached(&self) -> bool {
        self.exec.is_some()
    }
    fn populate(&mut self, first: u64, count: u64) -> Result<(), Errno> {
        let result = self.exec.as_mut().unwrap().populate(first, count).map_err(|error| Errno(error.errno()));
        if result == Err(Errno(EINTR)) && self.leak_on_kill {
            core::mem::forget(self.exec.take());
        }
        result
    }
    fn map_file(&mut self, start: u64, end: u64, pgoff: u64, flags: u32, now: std::ops::Range<u64>) -> Result<(), Errno> {
        let prot = Protection::from_bits_truncate(crate::exec_elf::prot_bits(flags));
        let vma = self.exec.as_ref().unwrap().map(&mut self.table, start, end, pgoff, prot, now).unwrap();
        self.vmas.push(vma);
        Ok(())
    }
    fn copy_file(&mut self, index: u64, dst: *mut u8, len: usize) -> Result<(), Errno> {
        // SAFETY: `dst` is the page private_page just gave this image.
        unsafe { self.exec.as_ref().unwrap().copy(index, dst, len) }.map_err(|_| Errno(5))
    }
    fn zero(&mut self, _: u64, _: u64, _: u32) -> Result<(), Errno> {
        Ok(())
    }
    fn fall_back(&mut self) {
        self.exec = None;
    }
}

/// Exec `node` as process `pid` (`MappedElf::load`'s order: admit it to its
/// cache, read its headers, load it), with `wait` as the park a held exec
/// makes. The image is dropped when the exec ends, as a failed exec drops
/// its target and its unpublished table.
fn exec_as(pid: u64, fs: &dyn FileSystem, node: &Arc<VNode>, transfer: &dyn MappingIo, wait: Option<HostWait>, leak_on_kill: bool)
    -> Result<(), Errno>
{
    PID.with(|slot| slot.set(pid));
    WAIT.with(|slot| *slot.borrow_mut() = wait);
    let result = crate::exec::read_image(
        fs, node, MountFlags::default(), &Credentials::kernel(), || false, false,
        |size, read| {
            let mut target = Target {
                exec: ExecImage::new(node, transfer, crate::exec_cache::unlisted()),
                table: ProcessPageTable::default(),
                vmas: Vec::new(),
                owned: Vec::new(),
                leak_on_kill,
            };
            let mut header = [0; 64];
            read(0, &mut header)?;
            let headers = Headers::read(&header, size, EM_X86_64, USER_END, read)?;
            // SAFETY: private_page gives the loader pages the image owns.
            unsafe { headers.load_image(read, &mut target, 0)? };
            Ok(())
        },
    );
    PID.with(|slot| slot.set(0));
    WAIT.with(|slot| slot.borrow_mut().take());
    result.map(|_| ())
}

/// What a killed exec left: the state op 7 reported for it, and the kernel
/// heap bytes and frames it still holds once its error has returned.
struct Killed {
    exec: Result<(), Errno>,
    state: u32,
    /// The state op 7 reported, and the heap bytes the exec held, while it was held.
    held: Option<(u32, isize)>,
    heap: isize,
    frames: isize,
}

impl Killed {
    /// Whether the kill landed while the exec was held and freed what it held.
    fn freed(&self) -> Result<(), String> {
        if self.exec != Err(Errno(EINTR)) {
            return Err(format!("the killed exec returned {:?}, not EINTR", self.exec));
        }
        match self.held {
            Some((exec_stall::STALLED, bytes)) if bytes > 0 => {}
            held => return Err(format!("while held the exec reported {held:?}, not STALLED with heap in use")),
        }
        if self.state != exec_stall::KILLED {
            return Err(format!("op 7 reported state {} after the kill, not KILLED", self.state));
        }
        if self.heap != 0 || self.frames != 0 {
            return Err(format!("the killed exec left {} heap bytes and {} frames", self.heap, self.frames));
        }
        Ok(())
    }
}

/// Exec a resident image as an armed process, and kill it while it is held.
fn kill_held_exec(pid: u64, leak_on_kill: bool) -> Killed {
    let _slot = SLOT.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let (fs, node) = fixture(&program());
    let io = transfer(&node);
    // Unarmed, the exec passes the point; it makes its pages resident, as the
    // case's unmeasured first exec does.
    let passed = exec_as(pid, fs.as_ref(), &node, &*io, Some(Box::new(|_| panic!("an unarmed exec was held"))), false);
    assert_eq!(passed, Ok(()));
    // The test's own record of the hold is allocated before the reading.
    let held = std::rc::Rc::new(std::cell::Cell::new(None));
    let seen = held.clone();
    let (heap, frames) = (heap_live(), live_host_frames());
    EXEC_STALL.arm(pid).unwrap();
    let exec = exec_as(pid, fs.as_ref(), &node, &*io, Some(Box::new(move |still_held| {
        assert!(still_held(), "the hold ended before the kill");
        seen.set(Some((EXEC_STALL.state(pid), heap_live() - heap)));
        exec_stall::Wait::Killed
    })), leak_on_kill);
    let killed = Killed {
        exec,
        state: EXEC_STALL.state(pid),
        held: held.get(),
        heap: heap_live() - heap,
        frames: live_host_frames() - frames,
    };
    // The point is one-shot: the same process's next exec passes it.
    let again = exec_as(pid, fs.as_ref(), &node, &*io, Some(Box::new(|_| panic!("a disarmed exec was held"))), false);
    assert_eq!(again, Ok(()));
    killed
}

#[test]
fn a_kill_while_an_exec_is_held_frees_the_execs_heap() {
    let killed = kill_held_exec(41, false);
    killed.freed().unwrap();
}

#[test]
fn a_leak_on_the_kill_path_fails_the_check() {
    let killed = kill_held_exec(42, true);
    let found = killed.freed().expect_err("the seeded leak passed the check");
    assert!(found.contains("left"), "{found}");
}

#[test]
fn only_the_armed_process_is_held_and_a_release_lets_its_exec_go_on() {
    let _slot = SLOT.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let (fs, node) = fixture(&program());
    let io = transfer(&node);
    EXEC_STALL.arm(43).unwrap();
    let other = exec_as(44, fs.as_ref(), &node, &*io, Some(Box::new(|_| panic!("an unarmed process was held"))), false);
    assert_eq!(other, Ok(()));
    assert_eq!(EXEC_STALL.state(43), exec_stall::ARMED, "another process's exec took the arming");
    let released = exec_as(43, fs.as_ref(), &node, &*io, Some(Box::new(|held| {
        assert_eq!(EXEC_STALL.arm(45), Err(exec_stall::Busy), "a held process was re-armed");
        assert!(EXEC_STALL.release(), "the release found no held process");
        assert!(!held(), "the release did not end the hold");
        exec_stall::Wait::Released
    })), false);
    assert_eq!(released, Ok(()));
    assert_eq!(EXEC_STALL.state(43), exec_stall::RELEASED);

    EXEC_STALL.arm(43).unwrap();
    assert!(!EXEC_STALL.release(), "disarming an unheld process must not wake a waiter");
    assert_eq!(EXEC_STALL.state(43), exec_stall::IDLE, "release must clear the unused arm");
    assert_eq!(
        EXEC_STALL.hold(43, |_| panic!("a disarmed process was held")),
        Ok(())
    );
}

