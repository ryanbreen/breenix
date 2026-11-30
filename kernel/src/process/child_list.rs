//! A row's children (E1-13b).
//!
//! Each child is one node, which fork, clone and spawn allocate before they
//! publish the child (`try_reserve_one`, refused with ENOMEM). An exit then
//! hands the exiting row's children to their reaper by relinking the nodes
//! (`append`), and removing a child frees its node, so no step of an exit
//! allocates: an exit cannot be refused memory, and it cannot return an
//! error either.

use alloc::boxed::Box;

use super::ProcessId;

struct Node {
    pid: ProcessId,
    next: Option<Box<Node>>,
}

/// The children of one row, in the order they were added.
#[derive(Default)]
pub struct ChildList {
    head: Option<Box<Node>>,
    len: usize,
    /// A node allocated for the next child (`try_reserve_one`).
    spare: Option<Box<Node>>,
}

/// The children in a `ChildList`, first added first.
pub struct Iter<'a> {
    next: Option<&'a Node>,
}

impl<'a> Iterator for Iter<'a> {
    type Item = &'a ProcessId;

    fn next(&mut self) -> Option<&'a ProcessId> {
        let node = self.next?;
        self.next = node.next.as_deref();
        Some(&node.pid)
    }
}

/// A child's node could not be allocated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NoChildRoom;

impl ChildList {
    pub const fn new() -> Self {
        ChildList { head: None, len: 0, spare: None }
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.head.is_none()
    }

    pub fn iter(&self) -> Iter<'_> {
        Iter { next: self.head.as_deref() }
    }

    pub fn contains(&self, pid: &ProcessId) -> bool {
        self.iter().any(|child| child == pid)
    }

    /// Room for one more child: its node, allocated now so that
    /// `push_reserved` does not allocate.
    pub fn try_reserve_one(&mut self) -> Result<(), NoChildRoom> {
        if self.spare.is_none() {
            let node = Box::try_new(Node { pid: ProcessId::new(0), next: None }).map_err(|_| NoChildRoom)?;
            self.spare = Some(node);
        }
        Ok(())
    }

    /// Add `pid` last, in the node `try_reserve_one` allocated.
    pub fn push_reserved(&mut self, pid: ProcessId) {
        let mut node = self.spare.take().expect("child added past the room reserved for it");
        node.pid = pid;
        *self.tail_link() = Some(node);
        self.len += 1;
    }

    /// Move each child of `other` to the end of this list, in their order,
    /// by relinking their nodes, with no allocation. `other` is left empty.
    pub fn append(&mut self, other: &mut ChildList) {
        let Some(moved) = other.head.take() else {
            return;
        };
        *self.tail_link() = Some(moved);
        self.len += core::mem::take(&mut other.len);
        if self.spare.is_none() {
            self.spare = other.spare.take();
        }
    }

    /// Keep only the children `keep` accepts; the others' nodes are freed.
    pub fn retain(&mut self, mut keep: impl FnMut(&ProcessId) -> bool) {
        let mut rest = self.head.take();
        let mut link = &mut self.head;
        while let Some(mut node) = rest {
            rest = node.next.take();
            if keep(&node.pid) {
                *link = Some(node);
                link = &mut link.as_mut().expect("the node just linked").next;
            } else {
                self.len -= 1;
            }
        }
    }

    pub fn clear(&mut self) {
        self.retain(|_| false);
    }

    /// The empty link after the last node.
    fn tail_link(&mut self) -> &mut Option<Box<Node>> {
        let mut link = &mut self.head;
        while link.is_some() {
            link = &mut link.as_mut().expect("a linked node").next;
        }
        link
    }
}

impl Drop for ChildList {
    /// Free the nodes one at a time: the default drop of a long list would
    /// recurse once per child on the kernel stack.
    fn drop(&mut self) {
        self.clear();
    }
}
