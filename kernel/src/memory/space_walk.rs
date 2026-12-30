//! A walk over the address spaces that there are, one at a time and with no
//! lock held between them, for a revocation that takes pages out of each.
//!
//! The spaces are taken in the order of their numbers (`AddressSpace::id`), which
//! go up and are not used again. A process number says nothing about when its
//! process was made: numbers come around, and clone3(2) can choose one.
//!
//! The walk ends at the highest number that there was at its start. Processes that
//! fork or exec without end make new spaces as fast as a walk passes them, so one
//! that went on to the last space would not end while they run. Its caller has
//! first made sure that a space made later cannot get the pages, and says why.
use crate::memory::{address_space::AddressSpace, fork_copy, process_memory::last_address_space};
use alloc::sync::Arc;

pub(crate) struct SpaceWalk {
    /// The number of the last space that was walked to its end.
    walked: u64,
    /// The highest number at the start.
    last: Option<u64>,
}

/// What a walk comes to next.
pub(crate) enum Next {
    /// A space, to walk and then report (`SpaceWalk::walked`).
    Space(Arc<AddressSpace>),
    /// The child that a fork is building, whose pages may have been copied before its
    /// parent lost them. The caller waits for it with no lock held
    /// (`fork_copy::wait_for_child`) and asks again.
    Child(u64),
    End,
}

impl SpaceWalk {
    pub(crate) const fn new() -> Self {
        Self { walked: 0, last: None }
    }

    /// The highest number at the start. It is read under PROCESS_MANAGER, which every
    /// space is published under: one published before this has a number up to it, and one
    /// published later sees all that the caller did before the walk.
    fn last(&mut self) -> u64 {
        *self.last.get_or_insert_with(last_address_space)
    }

    /// The next space of a process, under PROCESS_MANAGER.
    pub(crate) fn next_row(&mut self, manager: &crate::process::ProcessManager) -> Option<Arc<AddressSpace>> {
        let (walked, last) = (self.walked, self.last());
        manager
            .iter_processes()
            .filter_map(|(_, process)| process.address_space.as_ref())
            .filter(|space| walked < space.id() && space.id() <= last)
            .min_by_key(|space| space.id())
            .cloned()
    }

    /// The next space, of a process or of a fork's child, under PROCESS_MANAGER.
    pub(crate) fn next(&mut self, manager: &crate::process::ProcessManager) -> Next {
        let row = self.next_row(manager);
        let before = row.as_ref().map_or(self.last() + 1, |space| space.id());
        if let Some(child) = fork_copy::forming_between(self.walked, before) {
            return Next::Child(child);
        }
        row.map_or(Next::End, Next::Space)
    }

    /// `space` has none of the pages any more.
    pub(crate) fn walked(&mut self, space: &AddressSpace) {
        self.walked = space.id();
    }
}
