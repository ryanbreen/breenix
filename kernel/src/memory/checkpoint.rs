//! Backing for the filesystem's bounded checkpoint attempt. The worker
//! selects it only while executing a funded checkpoint. Ordinary allocation
//! and allocation from interrupt context continue through the kernel heap.

use super::heap_index::Heap;
use crate::irq_safe_mutex::IrqSafeMutex;
use alloc::{
    alloc::{alloc, dealloc},
    vec::Vec,
};
use core::{
    alloc::Layout,
    ptr::{self, NonNull},
    sync::atomic::{AtomicUsize, Ordering},
};

#[derive(Clone, Copy, Debug)]
pub(crate) struct NoMemory;

pub(crate) struct Workspace {
    backing: Vec<u64>,
    _budget: Budget,
    heap: IrqSafeMutex<Heap>,
    active: core::sync::atomic::AtomicBool,
}

static WORKSPACE_BYTES: AtomicUsize = AtomicUsize::new(0);
struct Budget(usize);

impl Budget {
    fn take(bytes: usize, limit: usize) -> Result<Self, NoMemory> {
        WORKSPACE_BYTES
            .fetch_update(Ordering::AcqRel, Ordering::Relaxed, |used| {
                used.checked_add(bytes).filter(|total| *total <= limit)
            })
            .map_err(|_| NoMemory)?;
        Ok(Self(bytes))
    }
}
impl Drop for Budget {
    fn drop(&mut self) {
        WORKSPACE_BYTES.fetch_sub(self.0, Ordering::Release);
    }
}

impl Workspace {
    pub(crate) fn new(bytes: usize, total_limit: usize) -> Result<Self, NoMemory> {
        assert!(bytes >= 16 && bytes.is_multiple_of(8) && bytes < u32::MAX as usize);
        let budget = Budget::take(bytes, total_limit)?;
        let mut backing = Vec::new();
        backing.try_reserve_exact(bytes / 8).map_err(|_| NoMemory)?;
        backing.resize(bytes / 8, 0);
        let mut heap = Heap::empty();
        // SAFETY: backing is exclusively owned and never resized.
        unsafe { heap.init(backing.as_mut_ptr().cast(), bytes) };
        Ok(Self {
            backing,
            _budget: budget,
            heap: IrqSafeMutex::new(heap),
            active: core::sync::atomic::AtomicBool::new(false),
        })
    }

    pub(crate) fn capacity(&self) -> usize {
        self.backing.len() * 8
    }

    pub(crate) fn free(&self) -> usize {
        self.heap.lock().free()
    }

    pub(crate) fn checkout(&self) -> Option<Checkout<'_>> {
        self.active
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .ok()
            .map(|_| Checkout(self))
    }

    fn contains(&self, address: usize) -> bool {
        let start = self.backing.as_ptr().addr();
        (start..start + self.capacity()).contains(&address)
    }
}

pub(crate) struct Checkout<'a>(&'a Workspace);
impl Drop for Checkout<'_> {
    fn drop(&mut self) {
        self.0.active.store(false, Ordering::Release);
    }
}

/// A loan is an individual allocation made before admission. Its original
/// layout travels with it until ordinary destruction of the installed owner.
struct Loan {
    layout: Layout,
    // Provided memory, following this header at `offset`.
    offset: usize,
    next: usize,
    owner: usize,
}
impl Loan {
    fn allocate(size: usize, next: usize, owner: usize) -> Result<usize, NoMemory> {
        let payload = Layout::from_size_align(size, 16).map_err(|_| NoMemory)?;
        let (layout, offset) = Layout::new::<Loan>()
            .extend(payload)
            .map_err(|_| NoMemory)?;
        let storage = NonNull::new(unsafe { alloc(layout) }).ok_or(NoMemory)?;
        unsafe {
            storage.cast::<Loan>().write(Self {
                layout,
                offset,
                next,
                owner,
            })
        };
        Ok(storage.as_ptr().expose_provenance())
    }

    // SAFETY: address was obtained from Loan::allocate and has not been freed.
    unsafe fn get(address: usize) -> &'static mut Self {
        unsafe { &mut *ptr::with_exposed_provenance_mut(address) }
    }

    fn size(&self) -> usize {
        self.layout.size() - self.offset
    }

    unsafe fn release(address: usize) {
        let layout = unsafe { Self::get(address) }.layout;
        unsafe { dealloc(ptr::with_exposed_provenance_mut(address), layout) };
    }
}

// Slots are supplied by layout class. Once handed to a persistent owner, the
// slot leaves the available list. Drop returns all unused credits even while
// installed objects still own the slots they took.
struct Class {
    size: usize,
    first: usize,
}
static NEXT_CREDIT: AtomicUsize = AtomicUsize::new(1);
pub(crate) struct Credits {
    id: usize,
    unused: IrqSafeMutex<Vec<Class>>,
}

impl Credits {
    pub(crate) fn new(classes: &[(usize, usize)]) -> Result<Self, NoMemory> {
        assert!(classes
            .windows(2)
            .all(|classes| classes[0].0 < classes[1].0));
        let id = NEXT_CREDIT.fetch_add(1, Ordering::Relaxed);
        assert_ne!(id, 0);
        let mut credits = Self {
            id,
            unused: IrqSafeMutex::new(Vec::new()),
        };
        credits
            .unused
            .get_mut()
            .try_reserve_exact(classes.len())
            .map_err(|_| NoMemory)?;
        for &(size, count) in classes {
            credits.unused.get_mut().push(Class { size, first: 0 });
            let class = credits.unused.get_mut().last_mut().expect("new class");
            for _ in 0..count {
                class.first = Loan::allocate(size, class.first, id)?;
            }
        }
        Ok(credits)
    }

    pub(crate) fn run<T>(&self, run: impl FnOnce() -> T) -> T {
        with_source(Source::Credit(self), Some(self), run)
    }

    fn take(&self, layout: Layout, installed: &mut [usize; LOAN_BUCKETS]) -> *mut u8 {
        if layout.align() > 16 {
            return ptr::null_mut();
        }
        let mut unused = self.unused.lock();
        let Some(class) = unused
            .iter_mut()
            .find(|class| class.size >= layout.size() && class.first != 0)
        else {
            return ptr::null_mut();
        };
        let address = class.first;
        let loan = unsafe { Loan::get(address) };
        class.first = loan.next;
        let payload = address + loan.offset;
        let bucket = &mut installed[loan_bucket(payload)];
        loan.next = *bucket;
        *bucket = address;
        ptr::with_exposed_provenance_mut(payload)
    }

    fn give(&self, address: usize, loan: &mut Loan) {
        let mut unused = self.unused.lock();
        let class = unused
            .iter_mut()
            .find(|class| class.size == loan.size())
            .expect("loan's class");
        loan.next = class.first;
        class.first = address;
    }
}

impl Drop for Credits {
    fn drop(&mut self) {
        for class in self.unused.get_mut().iter() {
            let mut address = class.first;
            while address != 0 {
                let next = unsafe { Loan::get(address) }.next;
                unsafe { Loan::release(address) };
                address = next;
            }
        }
    }
}

#[derive(Clone, Copy)]
enum Source<'a> {
    Heap,
    Scratch(&'a Workspace),
    Credit(&'a Credits),
}

struct Scope<'a> {
    token: usize,
    source: Source<'a>,
    credits: Option<&'a Credits>,
    next: usize,
}

const LOAN_BUCKETS: usize = 256;

fn loan_bucket(address: usize) -> usize {
    // Distribute aligned slots within a span as well as across spans.
    ((address >> 4) ^ (address >> 12) ^ (address >> 20)) & (LOAN_BUCKETS - 1)
}

struct Routing {
    active: usize,
    installed: [usize; LOAN_BUCKETS],
}

static ROUTING: IrqSafeMutex<Routing> = IrqSafeMutex::new(Routing {
    active: 0,
    installed: [0; LOAN_BUCKETS],
});
static ACTIVE: AtomicUsize = AtomicUsize::new(0);
static LOANS: AtomicUsize = AtomicUsize::new(0);

impl Routing {
    fn scopes(&self) -> impl Iterator<Item = &Scope<'_>> {
        core::iter::successors(
            NonNull::new(ptr::with_exposed_provenance_mut::<Scope<'_>>(self.active)),
            |scope| {
                NonNull::new(ptr::with_exposed_provenance_mut(
                    unsafe { scope.as_ref() }.next,
                ))
            },
        )
        .map(|scope| unsafe { scope.as_ref() })
    }
}

// The registration lives on this synchronous call's stack. Links are
// removed under ROUTING before the stack slot or the sources can go away.
fn with_source<T>(source: Source<'_>, credits: Option<&Credits>, run: impl FnOnce() -> T) -> T {
    let token = thread_token();
    assert_ne!(token, usize::MAX);
    let mut scope = Scope {
        token,
        source,
        credits,
        next: 0,
    };
    let address = (&raw mut scope).expose_provenance();
    {
        let mut routing = ROUTING.lock();
        scope.next = core::mem::replace(&mut routing.active, address);
        ACTIVE.fetch_add(1, Ordering::Release);
    }
    struct Registration(usize);
    impl Drop for Registration {
        fn drop(&mut self) {
            let mut routing = ROUTING.lock();
            let mut link = &mut routing.active;
            loop {
                assert_ne!(*link, 0);
                let entry: &mut Scope<'_> =
                    unsafe { &mut *ptr::with_exposed_provenance_mut(*link) };
                if *link == self.0 {
                    *link = entry.next;
                    ACTIVE.fetch_sub(1, Ordering::Release);
                    break;
                }
                link = &mut entry.next;
            }
        }
    }
    let _registration = Registration(address);
    let result = run();
    drop(_registration);
    // Keep the registration's storage live through removal.
    core::hint::black_box(&scope);
    result
}

pub(crate) fn funded<T>(
    workspace: Option<&Workspace>,
    credits: &Credits,
    run: impl FnOnce() -> T,
) -> T {
    with_source(
        workspace.map_or(Source::Heap, Source::Scratch),
        Some(credits),
        run,
    )
}

pub(crate) fn persistent<T>(run: impl FnOnce() -> T) -> T {
    if ACTIVE.load(Ordering::Acquire) == 0 || !ordinary_context() {
        return run();
    }
    let token = thread_token();
    let credits = ROUTING
        .lock()
        .scopes()
        .find(|scope| scope.token == token)
        .and_then(|scope| scope.credits)
        .map(|credits| credits as *const Credits);
    // The surrounding scope on this thread holds the reference for the
    // duration of run. The registry lock is never held across run.
    match credits {
        Some(credits) => unsafe { &*credits }.run(run),
        None => run(),
    }
}

pub(crate) fn using_credit() -> bool {
    if ACTIVE.load(Ordering::Acquire) == 0 || !ordinary_context() {
        return false;
    }
    let token = thread_token();
    ROUTING
        .lock()
        .scopes()
        .find(|scope| scope.token == token)
        .is_some_and(|scope| matches!(scope.source, Source::Credit(_)))
}

pub(crate) fn is_funded() -> bool {
    if ACTIVE.load(Ordering::Acquire) == 0 || !ordinary_context() {
        return false;
    }
    let token = thread_token();
    ROUTING
        .lock()
        .scopes()
        .find(|scope| scope.token == token)
        .is_some_and(|scope| scope.credits.is_some())
}

pub(crate) fn using_scratch() -> bool {
    if ACTIVE.load(Ordering::Acquire) == 0 || !ordinary_context() {
        return false;
    }
    let token = thread_token();
    ROUTING
        .lock()
        .scopes()
        .find(|scope| scope.token == token)
        .is_some_and(|scope| matches!(scope.source, Source::Scratch(_)))
}

#[cfg(not(test))]
fn ordinary_context() -> bool {
    #[cfg(target_arch = "aarch64")]
    return !(crate::per_cpu_aarch64::in_irq_context() || crate::per_cpu_aarch64::deferred_held());
    #[cfg(target_arch = "x86_64")]
    return !(crate::per_cpu::in_irq_context() || crate::per_cpu::deferred_held());
}

#[cfg(not(test))]
fn thread_token() -> usize {
    crate::fs::breenfs::node_cache::thread_token()
}

#[cfg(test)]
fn ordinary_context() -> bool {
    true
}

#[cfg(test)]
fn thread_token() -> usize {
    crate::node_cache::thread_token()
}

/// Some(null) reports exhaustion of a selected source. None leaves allocation
/// to the normal heap.
pub(crate) fn allocate(layout: Layout) -> Option<*mut u8> {
    if ACTIVE.load(Ordering::Acquire) == 0 || !ordinary_context() {
        return None;
    }
    let token = thread_token();
    let mut routing = ROUTING.lock();
    let source = routing.scopes().find(|scope| scope.token == token)?.source;
    Some(match source {
        Source::Heap => return None,
        Source::Scratch(workspace) => workspace
            .heap
            .lock()
            .allocate(layout)
            .0
            .map_or(ptr::null_mut(), NonNull::as_ptr),
        Source::Credit(credits) => {
            let ptr = unsafe { &*(credits as *const Credits) }.take(layout, &mut routing.installed);
            if !ptr.is_null() {
                LOANS.fetch_add(1, Ordering::Release);
            }
            ptr
        }
    })
}

/// SAFETY: ptr must name a live allocation.
pub(crate) unsafe fn release(ptr: *mut u8) -> bool {
    if ACTIVE.load(Ordering::Acquire) == 0 && LOANS.load(Ordering::Acquire) == 0 {
        return false;
    }
    let address = ptr.addr();
    let loan = {
        let mut routing = ROUTING.lock();
        for scope in routing.scopes() {
            if let Source::Scratch(workspace) = scope.source {
                if workspace.contains(address) {
                    unsafe {
                        workspace
                            .heap
                            .lock()
                            .deallocate(NonNull::new_unchecked(ptr))
                    };
                    return true;
                }
            }
        }
        let mut link = &mut routing.installed[loan_bucket(address)];
        loop {
            if *link == 0 {
                return false;
            }
            let loan = unsafe { Loan::get(*link) };
            if *link + loan.offset == address {
                let found = *link;
                *link = loan.next;
                LOANS.fetch_sub(1, Ordering::Release);
                let owner = loan.owner;
                if let Some(credits) = routing
                    .scopes()
                    .find_map(|scope| scope.credits.filter(|credits| credits.id == owner))
                {
                    credits.give(found, loan);
                    return true;
                }
                break found;
            }
            link = &mut loan.next;
        }
    };
    unsafe { Loan::release(loan) };
    true
}

/// If a scope is active, realloc must take the new layout from that source
/// and route the old layout back to its own source.
pub(crate) fn scoped() -> bool {
    if ACTIVE.load(Ordering::Acquire) == 0 || !ordinary_context() {
        return false;
    }
    let token = thread_token();
    ROUTING
        .lock()
        .scopes()
        .any(|scope| scope.token == token && !matches!(scope.source, Source::Heap))
}

/// Also route realloc after a credit has passed into the installed view.
pub(crate) fn owns(ptr: *mut u8) -> bool {
    if LOANS.load(Ordering::Acquire) == 0 {
        return false;
    }
    let routing = ROUTING.lock();
    let mut address = routing.installed[loan_bucket(ptr.addr())];
    while address != 0 {
        let loan = unsafe { Loan::get(address) };
        if address + loan.offset == ptr.addr() {
            return true;
        }
        address = loan.next;
    }
    false
}
