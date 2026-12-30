//! What a page waits for while another thread changes what is behind it
//! (`FaultOutcome::Moving`): a resize, a file's growth, or an mmap that still
//! installs it. A fault and a population sleep until that thread is done. It may
//! need this CPU and be of a class that goes after theirs, so to look again and
//! again would keep it from ever being done.
use crate::memory::{
    address_space::{AddressSpace, Lookup, Mapping},
    file_map::FaultOutcome,
};
use crate::fs::vfs::VNode;
use crate::ipc::shmem::ShmObject;
use crate::sync::{Progress, ProgressEnd};
use alloc::sync::Arc;

/// Whose size changes. It is held, so the wait can outlive the mapping.
pub(crate) enum Mover {
    /// A shared object, until its resize ends.
    Object(Arc<ShmObject>),
    /// A file, until its cache has come to its new size.
    File(Arc<VNode>),
}

impl AsRef<Progress> for Mover {
    fn as_ref(&self) -> &Progress {
        match self {
            Mover::Object(object) => object.resized(),
            Mover::File(file) => file.map.sized(),
        }
    }
}

/// What the page at `address` waits for, with the mapping lock of `space` held. Who
/// changes it moves the progress on every way out. `Again` when that is over by now.
fn mover(space: &AddressSpace, mapping: &Mapping, address: u64) -> Lookup<Mover> {
    let vma = mapping.vma_at(address);
    if crate::memory::anon_map::reserved_page_absent(space, vma, address) {
        return Lookup::WaitMapping;
    }
    let object = vma.and_then(|vma| vma.shm.as_ref()).map(|shm| shm.object());
    if let Some((object, seen)) = object.and_then(|object| Some((object, object.resize_to_wait_for()?))) {
        return Lookup::Wait(Mover::Object(object.clone()), seen);
    }
    match vma.and_then(|vma| vma.backing.as_ref()).and_then(|file| file.growth_to_wait_for()) {
        Some((file, seen)) => Lookup::Wait(Mover::File(file), seen),
        None => Lookup::Again,
    }
}

/// A resolution step's `FaultOutcome` for `address` as a lookup result.
pub(crate) fn lookup_of(space: &AddressSpace, mapping: &Mapping, address: u64, outcome: FaultOutcome) -> Lookup<Mover> {
    match outcome {
        FaultOutcome::NotFile => Lookup::Unhandled,
        FaultOutcome::Resolved => Lookup::Resolved,
        FaultOutcome::Signal(signal) => Lookup::Signal(signal),
        FaultOutcome::OutOfMemory => Lookup::NoMemory,
        FaultOutcome::Again => Lookup::Again,
        FaultOutcome::Moving => mover(space, mapping, address),
    }
}

/// Before a population looks again at the page at `address`, which it could not
/// install: sleep until the thread that changes what is behind it is done, with no
/// lock held. EINTR when a kill ends the sleep.
pub(crate) fn wait_to_populate(space: &AddressSpace, address: u64) -> Result<(), u64> {
    let mapping = space.read();
    let end = match mover(space, &mapping, address) {
        Lookup::Wait(target, seen) => {
            drop(mapping);
            target.as_ref().wait_past(seen)
        }
        Lookup::WaitMapping => {
            // Under the lock shared, no writer holds it: the next exclusive
            // release moves the sequence past this.
            let seen = space.mapping_progress().seq();
            drop(mapping);
            space.mapping_progress().wait_past(seen)
        }
        _ => {
            drop(mapping);
            // Another CPU has the page for a moment.
            ProgressEnd::NoMemory
        }
    };
    match end {
        ProgressEnd::Killed => return Err(crate::syscall::errno::EINTR as u64),
        ProgressEnd::NoMemory | ProgressEnd::NotSleepable => crate::task::park::retry_pause(),
        _ => {}
    }
    Ok(())
}
