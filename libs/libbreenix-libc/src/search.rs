//! The tables of <search.h> (POSIX.1-2024 XSH hcreate(), insque(), lsearch(),
//! tdelete(); hsearch(3), insque(3), lsearch(3), tsearch(3)): a hash table, a
//! linked list, a table that is searched in order, and a binary search tree.
//! The tree is kept balanced (an AVL tree), so that keys which come in order
//! cost no more than others.

use core::ffi::{c_void, CStr};
use core::ptr::null_mut;

use crate::pthread::set_errno;

const ESRCH: i32 = 3;
const ENOMEM: i32 = 12;

type Compare = unsafe extern "C" fn(*const c_void, *const c_void) -> i32;

// ---------------------------------------------------------------------------------
// The hash table: open addressing, in an array that hcreate allocates
// ---------------------------------------------------------------------------------

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Entry {
    key: *mut u8,
    data: *mut c_void,
}

struct HashTable {
    /// Null while there is no table. A slot whose key is null is free.
    slots: *mut Entry,
    /// A power of two.
    size: usize,
}

static mut HASH: HashTable = HashTable { slots: null_mut(), size: 0 };

/// ACTION of <search.h>.
const ENTER: i32 = 1;

#[no_mangle]
pub unsafe extern "C" fn hcreate(count: usize) -> i32 {
    let table = &mut *core::ptr::addr_of_mut!(HASH);
    if !table.slots.is_null() {
        return 0;
    }
    // A third more slots than entries keep the searches short.
    let size = count.checked_add(count / 3 + 1).and_then(usize::checked_next_power_of_two);
    let slots: *mut u8 = size.map_or(null_mut(), |size| crate::calloc(size, size_of::<Entry>()));
    if slots.is_null() {
        set_errno(ENOMEM);
        return 0;
    }
    *table = HashTable { slots: slots.cast(), size: size.unwrap_or(0) };
    1
}

/// The keys and the data belong to the program, which frees them itself.
#[no_mangle]
pub unsafe extern "C" fn hdestroy() {
    let table = &mut *core::ptr::addr_of_mut!(HASH);
    crate::free(table.slots.cast());
    *table = HashTable { slots: null_mut(), size: 0 };
}

/// FNV-1a, with the high bits mixed into the low ones that select a slot.
fn hash(key: &[u8]) -> usize {
    let hash = key.iter().fold(0xcbf2_9ce4_8422_2325u64, |hash, &b| (hash ^ u64::from(b)).wrapping_mul(0x100_0000_01b3));
    (hash ^ (hash >> 32)) as usize
}

#[no_mangle]
pub unsafe extern "C" fn hsearch(item: Entry, action: i32) -> *mut Entry {
    let table = &*core::ptr::addr_of!(HASH);
    let key = CStr::from_ptr(item.key.cast());
    let start = hash(key.to_bytes());
    for step in 0..table.size {
        let slot = table.slots.add(start.wrapping_add(step) & (table.size - 1));
        if (*slot).key.is_null() {
            if action == ENTER {
                *slot = item;
                return slot;
            }
            break;
        }
        if CStr::from_ptr((*slot).key.cast()) == key {
            return slot;
        }
    }
    set_errno(if action == ENTER { ENOMEM } else { ESRCH });
    null_mut()
}

// ---------------------------------------------------------------------------------
// The linked list: elements that begin with a next and a previous pointer
// ---------------------------------------------------------------------------------

#[repr(C)]
pub struct Link {
    next: *mut Link,
    previous: *mut Link,
}

#[no_mangle]
pub unsafe extern "C" fn insque(element: *mut Link, previous: *mut Link) {
    let next = if previous.is_null() { null_mut() } else { (*previous).next };
    *element = Link { next, previous };
    if !previous.is_null() {
        (*previous).next = element;
    }
    if !next.is_null() {
        (*next).previous = element;
    }
}

#[no_mangle]
pub unsafe extern "C" fn remque(element: *mut Link) {
    let Link { next, previous } = *element;
    if !previous.is_null() {
        (*previous).next = next;
    }
    if !next.is_null() {
        (*next).previous = previous;
    }
}

// ---------------------------------------------------------------------------------
// The table that is searched in order
// ---------------------------------------------------------------------------------

#[no_mangle]
pub unsafe extern "C" fn lfind(
    key: *const c_void, base: *const c_void, count: *mut usize, width: usize, compare: Compare,
) -> *mut c_void {
    (0..*count)
        .map(|index| base.cast::<u8>().add(index * width).cast::<c_void>())
        .find(|&element| compare(key, element) == 0)
        .map_or(null_mut(), <*const c_void>::cast_mut)
}

#[no_mangle]
pub unsafe extern "C" fn lsearch(
    key: *const c_void, base: *mut c_void, count: *mut usize, width: usize, compare: Compare,
) -> *mut c_void {
    let found = lfind(key, base, count, width, compare);
    if !found.is_null() {
        return found;
    }
    let end = base.cast::<u8>().add(*count * width);
    core::ptr::copy_nonoverlapping(key.cast::<u8>(), end, width);
    *count += 1;
    end.cast()
}

// ---------------------------------------------------------------------------------
// The tree
// ---------------------------------------------------------------------------------

/// A posix_tnode begins with the pointer to its key.
#[repr(C)]
pub struct Node {
    key: *const c_void,
    /// The subtree of the lower keys, and that of the higher ones.
    child: [*mut Node; 2],
    height: u8,
}

/// No tree is higher: one of height 90 has more nodes than 64 bits can count.
const HEIGHT: usize = 92;

/// The places of the nodes from the root to the one in hand.
struct Path {
    places: [*mut *mut Node; HEIGHT],
    len: usize,
}

impl Path {
    /// The way to `key`. The last place holds its node, or null where the
    /// node of that key would be.
    unsafe fn to(key: *const c_void, root: *mut *mut Node, compare: Compare) -> Self {
        let mut path = Path { places: [null_mut(); HEIGHT], len: 0 };
        let mut place = root;
        loop {
            path.push(place);
            let node = *place;
            if node.is_null() {
                return path;
            }
            let order = compare(key, (*node).key);
            if order == 0 {
                return path;
            }
            place = &mut (*node).child[usize::from(order > 0)];
        }
    }

    fn push(&mut self, place: *mut *mut Node) {
        self.places[self.len] = place;
        self.len += 1;
    }

    fn last(&self) -> *mut *mut Node {
        self.places[self.len - 1]
    }

    /// Balance the trees at the places before the last, from the bottom up.
    unsafe fn balance(&self) {
        for &place in self.places[..self.len - 1].iter().rev() {
            balance(place);
        }
    }
}

unsafe fn height(node: *const Node) -> u8 {
    if node.is_null() { 0 } else { (*node).height }
}

unsafe fn measure(node: *mut Node) {
    (*node).height = 1 + height((*node).child[0]).max(height((*node).child[1]));
}

/// Lift the child on `side` into its parent's place.
unsafe fn rotate(place: *mut *mut Node, side: usize) {
    let parent = *place;
    let child = (*parent).child[side];
    (*parent).child[side] = (*child).child[1 - side];
    (*child).child[1 - side] = parent;
    *place = child;
    measure(parent);
    measure(child);
}

unsafe fn balance(place: *mut *mut Node) {
    let node = *place;
    let [low, high] = (*node).child.map(|child| height(child));
    if low.abs_diff(high) < 2 {
        return measure(node);
    }
    let side = usize::from(high > low);
    let child = (*node).child[side];
    if height((*child).child[1 - side]) > height((*child).child[side]) {
        rotate(&mut (*node).child[side], 1 - side);
    }
    rotate(place, side);
}

#[no_mangle]
pub unsafe extern "C" fn tfind(key: *const c_void, root: *const *mut Node, compare: Compare) -> *mut Node {
    if root.is_null() {
        return null_mut();
    }
    *Path::to(key, root.cast_mut(), compare).last()
}

#[no_mangle]
pub unsafe extern "C" fn tsearch(key: *const c_void, root: *mut *mut Node, compare: Compare) -> *mut Node {
    if root.is_null() {
        return null_mut();
    }
    let path = Path::to(key, root, compare);
    let place = path.last();
    if !(*place).is_null() {
        return *place;
    }
    let node = crate::malloc(size_of::<Node>()).cast::<Node>();
    if node.is_null() {
        return null_mut();
    }
    node.write(Node { key, child: [null_mut(); 2], height: 1 });
    *place = node;
    path.balance();
    node
}

/// The result is the parent of the deleted node, and for the root, which has
/// none, a pointer that is not null and points to no node.
#[no_mangle]
pub unsafe extern "C" fn tdelete(key: *const c_void, root: *mut *mut Node, compare: Compare) -> *mut Node {
    if root.is_null() {
        return null_mut();
    }
    let mut path = Path::to(key, root, compare);
    let place = path.last();
    let node = *place;
    if node.is_null() {
        return null_mut();
    }
    let parent = if path.len > 1 { *path.places[path.len - 2] } else { root.cast() };
    let [low, high] = (*node).child;
    if low.is_null() || high.is_null() {
        *place = if low.is_null() { high } else { low };
    } else {
        // The node of the next higher key takes this one's place.
        let at = path.len;
        path.push(&mut (*node).child[1]);
        while !(**path.last()).child[0].is_null() {
            path.push(&mut (**path.last()).child[0]);
        }
        let next = *path.last();
        *path.last() = (*next).child[1];
        (*next).child = (*node).child;
        *place = next;
        path.places[at] = &mut (*next).child[1];
    }
    path.balance();
    crate::free(node.cast());
    parent
}

/// VISIT of <search.h>.
const PREORDER: i32 = 0;
const POSTORDER: i32 = 1;
const ENDORDER: i32 = 2;
const LEAF: i32 = 3;

type Action = unsafe extern "C" fn(*const Node, i32, i32);

unsafe fn walk(node: *const Node, action: Action, level: i32) {
    let [low, high] = (*node).child;
    if low.is_null() && high.is_null() {
        return action(node, LEAF, level);
    }
    action(node, PREORDER, level);
    if !low.is_null() {
        walk(low, action, level + 1);
    }
    action(node, POSTORDER, level);
    if !high.is_null() {
        walk(high, action, level + 1);
    }
    action(node, ENDORDER, level);
}

#[no_mangle]
pub unsafe extern "C" fn twalk(root: *const Node, action: Option<Action>) {
    if let (false, Some(action)) = (root.is_null(), action) {
        walk(root, action, 0);
    }
}
