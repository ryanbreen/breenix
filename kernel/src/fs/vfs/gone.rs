//! Files that inotify(7) watches and that have lost their last name. Such a watch
//! ends with IN_DELETE_SELF once nothing has the file open or mapped, which is when
//! its last VNode goes. While there is no such file, a VNode's end tests one flag.
use super::VNode;
use crate::sync::SpinLock;
use alloc::{sync::{Arc, Weak}, vec::Vec};
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

struct Gone {
    mount: usize,
    ino: u64,
    /// What the VNodes of the incarnation share.
    size: Weak<AtomicU64>,
    /// Told, with no lock held, when the last of them has gone.
    ended: fn(usize, u64),
}

static GONE: SpinLock<Vec<Gone>> = SpinLock::new(Vec::new());
static ANY: AtomicBool = AtomicBool::new(false);

/// `node`'s file has no name any more: tell `ended` after its last VNode, for
/// which the caller's can be the one. Without memory, at once.
pub fn mark(node: &VNode, ended: fn(usize, u64)) {
    let gone = Gone { mount: node.mount, ino: node.ino, size: Arc::downgrade(&node.size), ended };
    let mut list = GONE.lock();
    if list.iter().any(|other| Weak::ptr_eq(&other.size, &gone.size)) {
        return;
    }
    if list.try_reserve(1).is_err() {
        drop(list);
        return ended(node.mount, node.ino);
    }
    list.push(gone);
    ANY.store(true, Ordering::Release);
}

/// Whether a VNode that goes has to look (`leave`).
#[inline(always)]
pub(super) fn any() -> bool {
    ANY.load(Ordering::Relaxed)
}

/// A VNode with this `size` goes.
#[cold]
pub(super) fn leave(node: &mut VNode) {
    if !GONE.lock().iter().any(|gone| core::ptr::eq(gone.size.as_ptr(), Arc::as_ptr(&node.size))) {
        return;
    }
    // Its share of the size goes here, under the lock, so that the last of
    // several VNodes that go at once finds itself the last.
    let Ok(none) = Arc::try_new(AtomicU64::new(0)) else { return };
    let kept = usize::from(node.filesystem.keeps_size());
    let mut list = GONE.lock();
    let size = Arc::downgrade(&core::mem::replace(&mut node.size, none));
    let last = list.iter().position(|gone| Weak::ptr_eq(&gone.size, &size) && size.strong_count() <= kept);
    let gone = last.map(|at| list.swap_remove(at));
    ANY.store(!list.is_empty(), Ordering::Release);
    drop(list);
    if let Some(gone) = gone {
        (gone.ended)(gone.mount, gone.ino);
    }
}
