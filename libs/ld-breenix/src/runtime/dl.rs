//! POSIX.1-2024 dynamic load scope and the resident object registry.

use super::{
    call, fail, process, protect_relro, run_initializers, FileSet, Object, Scope, TlsModule,
    DEPENDENCIES, OBJECTS, PATH_MAX,
};
use crate::dl_abi::{DlInfo, DlRuntime, ObjectInfo};
use crate::elf::{Bytes, PT_LOAD};
use crate::object::{late_tls, static_tls, Bindings, ResolutionCache, Resolver};
use crate::order::{Order, Set};
use crate::symbol_hash::SymbolName;
use crate::{Error, InitState};
use core::cell::{OnceCell, UnsafeCell};
use core::ffi::{c_char, c_int, CStr};
use core::ops::Range;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use core::{ptr, slice};

const GLOBAL_HANDLE: usize = OBJECTS + 1;

#[derive(Clone, Copy)]
pub(super) struct Entry {
    pub object: Object<'static>,
    pub identity: Option<(u64, u64)>,
    info: ObjectInfo,
    dependencies: [u8; OBJECTS],
    dependency_count: usize,
    references: usize,
    global: bool,
}

struct Registry {
    entries: [Entry; OBJECTS],
    count: usize,
    global_references: usize,
    interpreter_info: ObjectInfo,
    page: u64,
    modules: usize,
    /// How many of `modules` the program started with. Theirs is the static
    /// thread-local data.
    static_modules: usize,
    order: Order<OBJECTS>,
    symbol_cache: ResolutionCache<'static, u64>,
    /// Storage for relocation's per-index binding table, kept here, not
    /// on the load frame. Each relocation clears it first.
    bindings: Bindings,
}

impl Registry {
    fn entries(&self) -> &[Entry] {
        &self.entries[..self.count]
    }

    /// Add the objects of one load, whose entries are in place.
    fn add(&mut self, load: &Load) {
        let entries = &self.entries;
        self.order.add(&load.slots[..load.count], |slot| {
            let entry = &entries[slot];
            entry.dependencies[..entry.dependency_count]
                .iter()
                .fold(0, |needs, &dep| needs | 1 << dep)
        });
    }

    /// The constructors to run next for the objects of `group`.
    fn start(&mut self, group: &mut Set) -> Option<Range<u64>> {
        let slot = self.order.start(group)?;
        Some(self.entries[slot].object.init.map_or(0..0, |init| init.range()))
    }

    /// The destructors to run next: a FINI_ARRAY, and then a DT_FINI.
    fn end(&mut self) -> Option<(Option<Range<u64>>, Option<u64>)> {
        let slot = self.order.end()?;
        Some(self.entries[slot].object.finalizers())
    }

    fn position(&self, object: Object<'_>) -> Option<usize> {
        self.entries().iter().position(|entry| {
            entry.object.name() == object.name() && entry.object.bias() == object.bias()
        })
    }

    fn group(&self, root: usize) -> impl Iterator<Item = usize> {
        let mut ordered = [0; OBJECTS];
        let mut count = 1;
        ordered[0] = root;
        let mut next = 0;
        while next < count {
            let entry = self.entries[ordered[next]];
            for &dep in &entry.dependencies[..entry.dependency_count] {
                let dep = usize::from(dep);
                if !ordered[..count].contains(&dep) {
                    ordered[count] = dep;
                    count += 1;
                }
            }
            next += 1;
        }
        ordered.into_iter().take(count)
    }

    fn reference(&mut self, index: usize, global: bool) -> Option<usize> {
        let entry = &mut self.entries[index];
        entry.references = entry.references.checked_add(1)?;
        if global {
            // Promotion can insert an earlier definition in the global scope.
            self.symbol_cache = ResolutionCache::new();
            for slot in self.group(index) {
                self.entries[slot].global = true;
            }
        }
        Some(index + 1)
    }

    fn symbol(&mut self, handle: usize, name: &[u8]) -> Option<u64> {
        let query = SymbolName::new(name);
        let global = handle == 0 || (handle == GLOBAL_HANDLE && self.global_references != 0);
        let scope = if global {
            0
        } else {
            self.object_handle(handle)? + 1
        };
        let first = if global {
            self.entries().iter().find(|entry| entry.global)?
        } else {
            &self.entries[scope - 1]
        };
        let hash = first.object.name_hash(&query);
        if let Some(address) = self.symbol_cache.get(scope, name, hash) {
            return Some(address);
        }
        let (canonical_name, address) = if global {
            Object::lookup_named_scope(
                self.entries()
                    .iter()
                    .filter(|entry| entry.global)
                    .map(|entry| entry.object),
                &query,
            )
        } else {
            Object::lookup_named_scope(
                self.group(scope - 1).map(|index| self.entries[index].object),
                &query,
            )
        }
        .ok()??;
        // Caller-owned dlsym strings need not outlive this call. The symbol
        // table name is resident alongside its definition.
        self.symbol_cache.insert(scope, canonical_name, hash, address);
        Some(address)
    }

    fn object_handle(&self, handle: usize) -> Option<usize> {
        let slot = handle.checked_sub(1)?;
        (self.entries().get(slot)?.references != 0).then_some(slot)
    }

    fn close(&mut self, handle: usize) -> Option<()> {
        if handle == GLOBAL_HANDLE {
            self.global_references = self.global_references.checked_sub(1)?;
        } else {
            let slot = self.object_handle(handle)?;
            self.entries[slot].references -= 1;
        }
        Some(())
    }

    fn object(&self, index: usize) -> Option<ObjectInfo> {
        match index {
            1 => Some(self.interpreter_info),
            i => self
                .entries()
                .get(i - usize::from(i > 1))
                .map(|entry| entry.info),
        }
    }

    fn address(&self, address: u64) -> Option<DlInfo> {
        if let Some(info) = self
            .entries()
            .iter()
            .find_map(|entry| entry.object.address_info(address))
        {
            return Some(info);
        }
        let interpreter = self.interpreter_info.object;
        let offset = address.checked_sub(interpreter.bias)?;
        // SAFETY: the kernel-mapped interpreter's PHDR table is resident.
        let table =
            unsafe { slice::from_raw_parts(interpreter.phdr.cast(), interpreter.phnum * 56) };
        let inside = table.chunks_exact(56).any(|data| {
            let header = Bytes {
                name: b"",
                data,
                offset: 0,
            };
            header.u32(0).ok() == Some(PT_LOAD)
                && header
                    .u64(16)
                    .ok()
                    .and_then(|start| offset.checked_sub(start))
                    .zip(header.u64(40).ok())
                    .is_some_and(|(delta, size)| delta < size)
        });
        inside.then_some(DlInfo {
            dli_fname: interpreter.name,
            dli_fbase: interpreter.bias as *mut _,
            dli_sname: ptr::null(),
            dli_saddr: ptr::null_mut(),
        })
    }

    fn global_handle(&mut self) -> Option<usize> {
        self.global_references = self.global_references.checked_add(1)?;
        Some(GLOBAL_HANDLE)
    }

    /// The handle of an object that is mapped and relocated, for `start` to
    /// run its constructors.
    fn open(&mut self, name: &[u8], global: bool) -> Option<usize> {
        if let Some(index) = self
            .entries()
            .iter()
            .position(|entry| entry.object.matches_name(name))
        {
            return self.reference(index, global);
        }
        let main = self.entries[0].object;
        let files = FileSet {
            main_path: main.name(),
            page: self.page,
            loaded: [const { OnceCell::new() }; OBJECTS - 1],
        };
        let mut path = [0; PATH_MAX];
        let root = Scope::open_name(main, name, &mut path, |path| {
            files.open(path, self.entries())
        })
        .ok()?;
        if let Some(index) = self.position(root) {
            return self.reference(index, global);
        }

        let mut objects = [root; OBJECTS];
        let mut edges = [Default::default(); DEPENDENCIES];
        let scope = Scope::load(root, &mut objects, &mut edges, &mut path, |path| {
            files.open(path, self.entries())
        })
        .ok()?;
        let mut slots = [0; OBJECTS];
        let mut next = self.count;
        for (slot, &object) in slots.iter_mut().zip(scope.objects()) {
            *slot = self.position(object).unwrap_or_else(|| {
                let slot = next;
                next += 1;
                slot
            });
        }
        let slots = &slots[..scope.objects().len()];
        if next > OBJECTS {
            return None;
        }

        let mut symbols = [main; OBJECTS];
        let mut symbol_slots = [0; OBJECTS];
        let mut symbol_count = 0;
        for (i, entry) in self.entries().iter().enumerate() {
            if entry.global || slots.contains(&i) {
                symbols[symbol_count] = entry.object;
                symbol_slots[symbol_count] = i as u8;
                symbol_count += 1;
            }
        }
        for (&object, &slot) in scope.objects().iter().zip(slots) {
            if slot >= self.count {
                symbols[symbol_count] = object;
                symbol_slots[symbol_count] = slot as u8;
                symbol_count += 1;
            }
        }

        let mut resolver = Resolver::new(&symbols[..symbol_count]);
        let mut pending = [None; OBJECTS];
        let mut modules = [TlsModule::default(); OBJECTS];
        let mut module_count = 0;
        // The module ID of each slot, or 0. All have one before the first
        // relocation, which can name another object's thread-local data.
        let mut module_ids = [0; OBJECTS];
        for (id, entry) in module_ids.iter_mut().zip(self.entries()) {
            *id = entry.info.object.tls_module_id;
        }
        for (&object, &slot) in scope.objects().iter().zip(slots) {
            if let Some(tls) = object.tls_module().filter(|_| slot >= self.count) {
                modules[module_count] = tls;
                module_count += 1;
                module_ids[slot] = self.modules + module_count;
            }
        }
        let late_resolver = if cfg!(target_arch = "aarch64") {
            libc_function(self.entries(), b"__breenix_libc_tlsdesc")
        } else {
            None
        };
        for (i, (&object, &slot)) in scope.objects().iter().zip(slots).enumerate() {
            if slot < self.count {
                continue;
            }
            let module = module_ids[slot];
            let info = object.info(module).ok()?;
            let identity = files.identity(object)?;
            let (dependencies, dependency_count) = dependencies(&scope, i, slots);
            resolver.bound = 0;
            let entries = &self.entries[..self.count];
            let static_modules = self.static_modules;
            let tls_base = |symbol: usize| {
                let slot = usize::from(symbol_slots[symbol]);
                match module_ids[slot] {
                    0 => None,
                    module if module <= static_modules => {
                        static_tls(entries.iter().map(|entry| entry.object), slot)
                    }
                    module => Some(late_tls(late_resolver?, module)),
                }
            };
            object
                .relocate_with_module(&mut resolver, &mut self.bindings, module, &tls_base, |patch| {
                    // SAFETY: relocation bounds this store to a writable pending load.
                    unsafe { (patch.address as *mut u64).write_unaligned(patch.value.to_le()) };
                })
                .ok()?;
            let bound = symbol_slots.iter().enumerate().filter(|&(at, _)| resolver.bound >> at & 1 != 0);
            self.order.bind(slot, bound.fold(0, |to, (_, &slot)| to | 1 << slot));
            if let Some(range) = object.relro() {
                protect_relro(range.start, range.end, self.page).ok()?;
            }
            pending[slot] = Some((object, info, identity, dependencies, dependency_count));
        }
        let load = Load::new(&scope, |object| (slots[object] >= self.count).then_some(slots[object])).ok()?;
        if module_count != 0 {
            register_tls(self.entries(), &modules[..module_count])?;
        }

        let root_slot = self.count;
        for (index, entry) in pending.iter().enumerate().take(next).skip(self.count) {
            let (object, info, identity, dependencies, dependency_count) =
                entry.expect("a reserved slot has a prepared object");
            self.entries[index] = Entry {
                // SAFETY: the FileSet owns these names, file views and load
                // mappings and is kept resident below.
                object: unsafe { core::mem::transmute::<Object<'_>, Object<'static>>(object) },
                identity: Some(identity),
                info,
                dependencies,
                dependency_count,
                global: false,
                references: 0,
            };
        }
        self.count = next;
        self.add(&load);
        self.modules += module_count;
        core::mem::forget(files);
        self.reference(root_slot, global)
    }
}

fn dependencies(scope: &Scope<'_, '_>, index: usize, slots: &[usize]) -> ([u8; OBJECTS], usize) {
    let mut dependencies = [0; OBJECTS];
    let mut count = 0;
    for dep in scope.dependencies(index).map(|dep| slots[dep] as u8) {
        if !dependencies[..count].contains(&dep) {
            dependencies[count] = dep;
            count += 1;
        }
    }
    (dependencies, count)
}

fn libc_function(entries: &[Entry], name: &[u8]) -> Option<u64> {
    let libc = entries
        .iter()
        .find(|entry| entry.object.matches_name(b"libc.so"))?;
    libc.object.lookup(name).ok()?
}

fn register_tls(entries: &[Entry], modules: &[TlsModule]) -> Option<()> {
    let address = libc_function(entries, b"__breenix_libc_register_tls")?;
    // SAFETY: this export of the hosted libc implements the private TLS ABI.
    let register: unsafe extern "C" fn(*const TlsModule, usize) -> c_int =
        unsafe { core::mem::transmute(address as usize) };
    // SAFETY: the templates are valid until registration returns. On success
    // their mapped images are kept resident for any subsequent thread access.
    (unsafe { register(modules.as_ptr(), modules.len()) } == 0).then_some(())
}

/// The calling thread's ID, which is never 0.
fn thread() -> u64 {
    process::gettid().unwrap_or_else(|error| fail(error)).raw()
}

/// A lock that its owner can take again. The owner is a thread ID, or 0.
struct Lock(AtomicU64);

impl Lock {
    fn acquire(&'static self) -> Guard {
        let tid = thread();
        loop {
            match self
                .0
                .compare_exchange(0, tid, Ordering::Acquire, Ordering::Relaxed)
            {
                Ok(_) => return Guard { lock: self, outer: true },
                Err(owner) if tid == owner => return Guard { lock: self, outer: false },
                Err(_) => {
                    let _ = process::yield_now();
                }
            }
        }
    }
}

struct Guard {
    lock: &'static Lock,
    outer: bool,
}

impl Drop for Guard {
    fn drop(&mut self) {
        if self.outer {
            self.lock.0.store(0, Ordering::Release);
        }
    }
}

struct State {
    /// Held for the whole of dlopen, dlclose, and dlsym, constructors included.
    /// The program starts without it. Exit takes it to wait for a dlopen in
    /// another thread, and lets go before the first destructor.
    load: Lock,
    /// Held for each use of the registry, and never while a constructor or a
    /// destructor runs: one can wait for a thread that unwinds. A thread that
    /// needs both takes `load` first.
    list: Lock,
    /// Whether `prepare_fork` took `list`, for the two handlers after it.
    forking: AtomicBool,
    registry: UnsafeCell<Option<Registry>>,
}

// SAFETY: startup initializes the registry on the initial thread. Thereafter
// only the thread owning `list` accesses the cell.
unsafe impl Sync for State {}

static STATE: State = State {
    load: Lock(AtomicU64::new(0)),
    list: Lock(AtomicU64::new(0)),
    forking: AtomicBool::new(false),
    registry: UnsafeCell::new(None),
};

fn with_registry<R>(apply: impl FnOnce(&mut Registry) -> R) -> R {
    let _held = STATE.list.acquire();
    // SAFETY: access is serialized by the lock. These closures do not invoke
    // guest constructors or reenter the registry.
    let state = unsafe { &mut *STATE.registry.get() };
    apply(state.as_mut().expect("loader API published after startup"))
}

/// The same, once no other thread is in dlopen.
fn while_none_loads<R>(apply: impl FnOnce(&mut Registry) -> R) -> R {
    let _held = STATE.load.acquire();
    with_registry(apply)
}

/// The registry slots of one load's objects, in the order in which they start.
struct Load {
    slots: [u8; OBJECTS],
    count: usize,
}

impl Load {
    /// `slot` gives the slot of an object of the scope that this load adds.
    fn new<'a>(scope: &Scope<'a, '_>, slot: impl Fn(usize) -> Option<usize>) -> Result<Self, Error<'a>> {
        let mut load = Self { slots: [0; OBJECTS], count: 0 };
        scope.start_order(&mut [InitState::default(); OBJECTS], |object| {
            if let Some(slot) = slot(object) {
                load.slots[load.count] = slot as u8;
                load.count += 1;
            }
        })?;
        Ok(load)
    }
}

/// Run the constructors of the object in slot `root`, and of all that it needs,
/// but for those that have begun.
pub(super) fn start(root: usize) {
    let mut group = with_registry(|registry| registry.group(root).fold(0, |set, slot| set | 1 << slot));
    while let Some(array) = with_registry(|registry| registry.start(&mut group)) {
        run_initializers(array);
    }
}

/// exit(3): end the objects that have started, once no other thread is in
/// dlopen. The destructors run without the lock, because one can wait for a
/// thread that opens or looks up. What starts meanwhile does not end. As in
/// Debian 13's C library, no object ends when the linked libraries are still
/// starting.
extern "C" fn finish() {
    if !with_registry(|registry| registry.order.has_started(0)) {
        return;
    }
    while_none_loads(|registry| registry.order.finish());
    while let Some((array, function)) = with_registry(Registry::end) {
        let array = array.unwrap_or_default();
        for slot in (array.start as usize..array.end as usize).step_by(8).rev() {
            // SAFETY: this slot lies in a FINI_ARRAY that the loader validated and relocated.
            let address = unsafe { (slot as *const usize).read_unaligned() };
            // SAFETY: the gABI FINI_ARRAY holds function pointers in the process ABI.
            unsafe { call(address) };
        }
        if let Some(address) = function {
            // SAFETY: DT_FINI is such a function, in an executable load.
            unsafe { call(address as usize) };
        }
    }
}

extern "C" fn prepare_fork() {
    let guard = STATE.list.acquire();
    STATE.forking.store(guard.outer, Ordering::Relaxed);
    core::mem::forget(guard);
}

extern "C" fn parent_after_fork() {
    if STATE.forking.load(Ordering::Relaxed) {
        STATE.list.0.store(0, Ordering::Release);
    }
}

/// Only the thread that called fork is in the child, with another ID. It keeps
/// the locks that it had before, and those of the other threads are free.
extern "C" fn child_after_fork() {
    let parent = STATE.list.0.load(Ordering::Relaxed);
    let child = thread();
    let loads = STATE.load.0.load(Ordering::Relaxed) == parent;
    STATE.load.0.store(if loads { child } else { 0 }, Ordering::Relaxed);
    let lists = !STATE.forking.load(Ordering::Relaxed);
    STATE.list.0.store(if lists { child } else { 0 }, Ordering::Release);
}

/// Have exit and fork call the loader. This comes before any constructor, so
/// what a constructor gives to atexit(3) runs before the destructors.
pub(super) fn register_with_libc(lookup: impl Fn(&'static [u8]) -> Option<u64>) {
    type Handler = extern "C" fn();
    if let Some(address) = lookup(b"atexit") {
        // SAFETY: this is the C library's atexit (ISO C17 7.22.4.2).
        let atexit: unsafe extern "C" fn(Handler) -> c_int =
            unsafe { core::mem::transmute(address as usize) };
        // SAFETY: the interpreter stays mapped until the process ends.
        if unsafe { atexit(finish) } != 0 {
            fail("atexit refused the loader");
        }
    }
    if let Some(address) = lookup(b"pthread_atfork") {
        // SAFETY: this is the C library's pthread_atfork (POSIX.1-2024).
        let atfork: unsafe extern "C" fn(Handler, Handler, Handler) -> c_int =
            unsafe { core::mem::transmute(address as usize) };
        // SAFETY: as above.
        if unsafe { atfork(prepare_fork, parent_after_fork, child_after_fork) } != 0 {
            fail("pthread_atfork refused the loader");
        }
    }
}

unsafe extern "C" fn open(name: *const c_char, global: bool) -> usize {
    if name.is_null() {
        return while_none_loads(Registry::global_handle).unwrap_or(0);
    }
    // SAFETY: the dlopen caller supplies a NUL-terminated filename.
    let name = unsafe { CStr::from_ptr(name) }.to_bytes();
    if name.is_empty() || name.len() >= PATH_MAX {
        return 0;
    }
    load(name, global)
}

/// The load frame holds the dependency walk, the new scope and its pending
/// objects. Keeping it out of `open` leaves dlopen(NULL) a small frame.
#[inline(never)]
fn load(name: &[u8], global: bool) -> usize {
    let _held = STATE.load.acquire();
    let Some(handle) = with_registry(|registry| registry.open(name, global)) else {
        return 0;
    };
    start(handle - 1);
    handle
}

extern "C" fn close(handle: usize) -> c_int {
    while_none_loads(|registry| registry.close(handle).map_or(-1, |()| 0))
}

unsafe extern "C" fn symbol(handle: usize, name: *const c_char, out: *mut u64) -> c_int {
    // SAFETY: libc forwards a NUL-terminated symbol name.
    let name = unsafe { CStr::from_ptr(name) }.to_bytes();
    let Some(address) = while_none_loads(|registry| registry.symbol(handle, name)) else {
        return -1;
    };
    // SAFETY: libc supplies a writable output word.
    unsafe { out.write(address) };
    0
}

unsafe extern "C" fn address(address: u64, out: *mut DlInfo) -> c_int {
    let Some(info) = with_registry(|registry| registry.address(address)) else {
        return 0;
    };
    // SAFETY: libc supplies a writable Dl_info.
    unsafe { out.write(info) };
    1
}

extern "C" fn count() -> usize {
    with_registry(|registry| registry.count + 1)
}

unsafe extern "C" fn object(index: usize, out: *mut ObjectInfo) -> bool {
    let Some(info) = with_registry(|registry| registry.object(index)) else {
        return false;
    };
    // SAFETY: libc supplies a writable ObjectInfo.
    unsafe { out.write(info) };
    true
}

static RUNTIME: DlRuntime = DlRuntime {
    open,
    close,
    symbol,
    address,
    count,
    object,
};

/// The initial file views, C names and runtime mappings stay resident.
pub(super) unsafe fn publish_initial(
    scope: &Scope<'_, '_>,
    files: &FileSet<'_>,
    page: u64,
    interpreter_info: ObjectInfo,
) -> &'static DlRuntime {
    let mut slots = [0; OBJECTS];
    for (i, slot) in slots.iter_mut().enumerate() {
        *slot = i;
    }
    let mut modules = 0;
    let mut entry = |index, object: Object<'_>| {
        let module = if object.tls_module().is_some() {
            modules += 1;
            modules
        } else {
            0
        };
        let identity = if index == 0 {
            None
        } else {
            Some(files
                .identity(object)
                .unwrap_or_else(|| fail("missing initial DSO identity")))
        };
        let info = object.info(module).unwrap_or_else(|error| fail(error));
        let (dependencies, dependency_count) = dependencies(scope, index, &slots);
        Entry {
            // SAFETY: the caller keeps the maps referenced by this object resident.
            object: unsafe { core::mem::transmute::<Object<'_>, Object<'static>>(object) },
            identity,
            info,
            dependencies,
            dependency_count,
            references: 0,
            global: true,
        }
    };
    let root = entry(0, scope.objects()[0]);
    let mut entries = [root; OBJECTS];
    for (index, &object) in scope.objects().iter().enumerate().skip(1) {
        entries[index] = entry(index, object);
    }

    let mut registry = Registry {
        entries,
        count: scope.objects().len(),
        global_references: 0,
        interpreter_info,
        modules,
        static_modules: modules,
        page,
        order: Order::new(),
        symbol_cache: ResolutionCache::new(),
        bindings: Bindings::new(),
    };
    // An object's slot in the registry is its index in the scope.
    registry.add(&Load::new(scope, Some).unwrap_or_else(|error| fail(error)));
    // SAFETY: this is the initial thread before the ABI table is published.
    unsafe { STATE.registry.get().write(Some(registry)) };
    &RUNTIME
}
