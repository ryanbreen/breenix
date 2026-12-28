//! Which loaded objects are ready, and which thread makes them so.
//!
//! No lock is held while a constructor runs, because it can wait for a thread
//! that opens, looks up, or unwinds. In its place each object has a state. An
//! open waits only for the objects that it needs, and starts those that nobody
//! has started. Until an object and all that it uses are ready, a global
//! lookup finds it only in the thread that loads or starts it.
//!
//! An object needs those that it names as its dependencies, which start before
//! it. It uses these and also the objects of `dlopen` that its symbols are bound
//! to, whether it names them or not. Those that came with the program count only
//! when it names them: lookups find them from the beginning, and Debian 13's C
//! library ends them before the objects of `dlopen` all the same.

/// A set of objects, by slot.
pub type Set = u128;

#[derive(Clone, Copy, PartialEq)]
enum State {
    Loaded,
    /// Its constructors run.
    Starting,
    Ready,
    /// The thread that ran its constructors is not in this child of fork, so it
    /// never becomes ready.
    Lost,
}

#[derive(Clone, Copy)]
struct Object {
    state: State,
    /// The thread that loads or starts it, or 0.
    thread: u64,
    /// The object that this thread waits for before it goes on with this one.
    waits_for: Option<u8>,
    /// Itself, and all that it needs, directly or not.
    needs: Set,
    /// Itself, and all that it uses, directly or not.
    uses: Set,
}

/// An open with RTLD_GLOBAL that has not returned yet.
#[derive(Clone, Copy)]
struct Offer {
    root: u8,
    thread: u64,
}

/// What an open does next.
#[derive(Debug, PartialEq)]
pub enum Step {
    /// Run the constructors of this object, and then call `ready`.
    Start(usize),
    /// Another thread is starting an object that this one needs. Ask again.
    Wait,
    Ready,
    /// It never becomes ready.
    Lost,
}

/// What exit does with the objects.
#[derive(Debug, PartialEq)]
pub enum Exit {
    /// End the next one.
    End,
    /// Another thread is in the middle of a dlopen. Ask again.
    Wait,
    /// The program is still starting in another thread. None ends then, as in
    /// Debian 13's C library. A constructor can wait for the thread that exits.
    Leave,
}

pub struct Starts<const N: usize> {
    objects: [Object; N],
    /// Every object. Those of one load stand in the order in which they start.
    order: [u8; N],
    count: usize,
    /// How many came with the program. Its own symbols are bound to them, so
    /// lookups find them from the beginning.
    initial: usize,
    unready: usize,
    /// The objects of the opens with RTLD_GLOBAL that have succeeded.
    global: Set,
    offers: [Offer; N],
    offer_count: usize,
}

impl<const N: usize> Starts<N> {
    pub const fn new() -> Self {
        Self {
            objects: [Object { state: State::Loaded, thread: 0, waits_for: None, needs: 0, uses: 0 }; N],
            order: [0; N],
            count: 0,
            initial: 0,
            unready: 0,
            global: 0,
            offers: [Offer { root: 0, thread: 0 }; N],
            offer_count: 0,
        }
    }

    /// Note the objects that the symbols of `object` are bound to, before `add`.
    pub fn bind(&mut self, object: usize, to: Set) {
        self.objects[object].uses = to;
    }

    /// Add the objects of one load, in the order in which they start. `needs`
    /// gives the objects that an object names as its dependencies.
    pub fn add(&mut self, load: &[u8], thread: u64, needs: impl Fn(usize) -> Set) {
        for &object in load {
            self.order[self.count] = object;
            self.count += 1;
            let object = usize::from(object);
            let entry = &mut self.objects[object];
            entry.thread = thread;
            entry.needs = needs(object) | 1 << object;
            // The initial objects have the first slots.
            entry.uses = entry.needs | entry.uses >> self.initial << self.initial;
        }
        self.reach(load, |object| &mut object.needs);
        self.reach(load, |object| &mut object.uses);
        if self.initial == 0 {
            self.initial = self.count;
        }
        self.unready += load.len();
    }

    /// Make `set` of each object of the load that was added last hold what it
    /// leads to by way of others.
    fn reach(&mut self, load: &[u8], set: impl Fn(&mut Object) -> &mut Set) {
        for &via in load {
            let through = *set(&mut self.objects[usize::from(via)]);
            for &object in load {
                let set = set(&mut self.objects[usize::from(object)]);
                if *set >> via & 1 != 0 {
                    *set |= through;
                }
            }
        }
        // What an earlier load brought in leads to nothing of this one.
        for &object in load {
            let direct = *set(&mut self.objects[usize::from(object)]);
            for &earlier in &self.order[..self.count - load.len()] {
                if direct >> earlier & 1 != 0 {
                    let through = *set(&mut self.objects[usize::from(earlier)]);
                    *set(&mut self.objects[usize::from(object)]) |= through;
                }
            }
        }
    }

    /// Whether `object` uses `other`, directly or not.
    pub fn uses(&self, object: usize, other: usize) -> bool {
        self.objects[object].uses >> other & 1 != 0
    }

    fn all(&self, set: Set, is: impl Fn(&Object) -> bool) -> bool {
        (0..N).all(|object| set >> object & 1 == 0 || is(&self.objects[object]))
    }

    /// The next thing that `thread` does to make `root` ready.
    pub fn step(&mut self, root: usize, thread: u64) -> Step {
        if self.unready == 0 {
            return Step::Ready;
        }
        self.waits(thread, None);
        let Object { needs, uses, .. } = self.objects[root];
        if self.is_lost(root) {
            for object in 0..N {
                let entry = &mut self.objects[object];
                if needs >> object & 1 != 0 && entry.state == State::Loaded && entry.thread == thread {
                    entry.thread = 0;
                }
            }
            return Step::Lost;
        }
        for at in 0..self.count {
            let object = usize::from(self.order[at]);
            if uses >> object & 1 == 0 {
                continue;
            }
            match self.objects[object].state {
                // One that is only bound to waits for its turn in the load
                // that this thread is in the middle of.
                State::Loaded if needs >> object & 1 != 0 || self.objects[object].thread != thread => {
                    self.objects[object].state = State::Starting;
                    self.objects[object].thread = thread;
                    return Step::Start(object);
                }
                // A constructor that opens its own object gets it as it is. So
                // does one of two that open the object of the other.
                State::Starting if !self.waits_on(object, thread) => {
                    self.waits(thread, Some(object as u8));
                    return Step::Wait;
                }
                _ => {}
            }
        }
        Step::Ready
    }

    /// Whether `object`, which is not ready, becomes so only after a constructor
    /// of `thread` returns.
    fn waits_on(&self, mut object: usize, thread: u64) -> bool {
        for _ in 0..N {
            let entry = &self.objects[object];
            if matches!(entry.state, State::Ready | State::Lost) {
                return false;
            }
            if entry.thread == thread {
                return true;
            }
            let Some(next) = entry.waits_for else {
                return false;
            };
            object = usize::from(next);
        }
        false
    }

    /// Note what the constructors that `thread` runs or is about to run wait for.
    fn waits(&mut self, thread: u64, object: Option<u8>) {
        for entry in &mut self.objects {
            if matches!(entry.state, State::Loaded | State::Starting) && entry.thread == thread {
                entry.waits_for = object;
            }
        }
    }

    /// The constructors of `object` have returned.
    pub fn ready(&mut self, object: usize) {
        self.objects[object].state = State::Ready;
        self.unready -= 1;
    }

    pub fn is_lost(&self, object: usize) -> bool {
        !self.all(self.objects[object].uses, |entry| entry.state != State::Lost)
    }

    pub fn all_ready(&self) -> bool {
        self.unready == 0
    }

    /// `thread` begins to open `root` with RTLD_GLOBAL. Until `settle` only its
    /// own lookups find the objects. One offer more than there is room for has
    /// no effect until then.
    pub fn offer(&mut self, root: usize, thread: u64) {
        if let Some(offer) = self.offers.get_mut(self.offer_count) {
            *offer = Offer { root: root as u8, thread };
            self.offer_count += 1;
        }
    }

    /// The open that `offer` announced ends. If it failed, the global scope is as before.
    pub fn settle(&mut self, root: usize, thread: u64, succeeded: bool) {
        let is_it = |offer: &Offer| usize::from(offer.root) == root && offer.thread == thread;
        if let Some(at) = self.offers[..self.offer_count].iter().rposition(is_it) {
            self.offer_count -= 1;
            self.offers[at] = self.offers[self.offer_count];
        }
        if succeeded {
            self.global |= self.objects[root].needs;
        }
    }

    /// Whether a global lookup of `thread` finds `object`. Another thread could
    /// call into an object whose constructors have not returned.
    pub fn is_global(&self, object: usize, thread: u64) -> bool {
        let entry = &self.objects[object];
        let in_scope = || {
            self.global >> object & 1 != 0
                || self.offers[..self.offer_count].iter().any(|offer| {
                    offer.thread == thread && self.objects[usize::from(offer.root)].needs >> object & 1 != 0
                })
        };
        let whole = || {
            self.unready == 0
                || entry.thread == thread
                || self.all(entry.uses, |entry| entry.state == State::Ready)
        };
        object < self.initial || in_scope() && whole()
    }

    /// What exit, which `thread` called, may do now. Constructors of other threads
    /// can use any object, so none ends while they run or are about to. One that
    /// waits for a constructor of `thread` itself never goes on.
    pub fn exit(&self, thread: u64) -> Exit {
        let mut exit = Exit::End;
        for (object, entry) in self.objects.iter().enumerate() {
            let unready = matches!(entry.state, State::Loaded | State::Starting);
            if !unready || entry.thread == 0 || entry.thread == thread {
                continue;
            }
            if object < self.initial {
                return Exit::Leave;
            }
            if !self.waits_on(object, thread) {
                exit = Exit::Wait;
            }
        }
        exit
    }

    /// Whether exit may end `object`. One whose constructors another thread is
    /// running does not end. One whose constructors called exit does.
    pub fn may_end(&self, object: usize, thread: u64) -> bool {
        let entry = &self.objects[object];
        entry.state == State::Ready || entry.state == State::Starting && entry.thread == thread
    }

    /// Only the thread that called fork is in the child, where its ID is `child`.
    pub fn fork(&mut self, parent: u64, child: u64) {
        for entry in &mut self.objects {
            entry.waits_for = None;
            if entry.thread == parent {
                entry.thread = child;
            } else {
                entry.thread = 0;
                if entry.state == State::Starting {
                    entry.state = State::Lost;
                }
            }
        }
        let mut kept = 0;
        for at in 0..self.offer_count {
            if self.offers[at].thread == parent {
                self.offers[kept] = Offer { thread: child, ..self.offers[at] };
                kept += 1;
            }
        }
        self.offer_count = kept;
    }
}

#[cfg(test)]
mod tests {
    use super::{Exit, Set, Starts, Step};

    const PROGRAM: usize = 0;
    const LINKED: usize = 1;

    fn set(objects: &[usize]) -> Set {
        objects.iter().fold(0, |set, object| set | 1 << object)
    }

    /// The program and a library that it is linked with, both ready.
    fn started() -> Starts<8> {
        let mut starts = Starts::new();
        starts.add(&[1, 0], 1, |object| set(&[&[LINKED][..], &[]][object]));
        assert_eq!(starts.step(PROGRAM, 1), Step::Start(LINKED));
        starts.ready(LINKED);
        assert_eq!(starts.step(PROGRAM, 1), Step::Start(PROGRAM));
        starts.ready(PROGRAM);
        assert_eq!(starts.step(PROGRAM, 1), Step::Ready);
        starts
    }

    #[test]
    fn an_open_waits_only_for_what_it_needs() {
        let mut starts = started();
        starts.add(&[2], 1, |_| 0);
        assert_eq!(starts.step(2, 1), Step::Start(2));
        // The constructor waits for thread 5, which opens a ready library and then a new one.
        assert_eq!(starts.step(LINKED, 5), Step::Ready);
        starts.add(&[3], 5, |_| set(&[LINKED]));
        assert_eq!(starts.step(3, 5), Step::Start(3));
        starts.ready(3);
        assert_eq!(starts.step(3, 5), Step::Ready);
        // Another that needs the object waits until it is ready.
        starts.add(&[4], 5, |_| set(&[2]));
        assert_eq!(starts.step(4, 5), Step::Wait);
        starts.ready(2);
        assert_eq!(starts.step(4, 5), Step::Start(4));
    }

    #[test]
    fn one_thread_runs_each_constructor() {
        let mut starts = started();
        starts.add(&[2, 3], 1, |object| set(&[&[][..], &[2]][object - 2]));
        assert_eq!(starts.step(3, 1), Step::Start(2));
        assert_eq!(starts.step(3, 5), Step::Wait);
        starts.ready(2);
        assert_eq!(starts.step(3, 5), Step::Start(3));
        assert_eq!(starts.step(3, 1), Step::Wait);
        starts.ready(3);
        assert_eq!(starts.step(3, 1), Step::Ready);
        assert!(starts.all_ready());
    }

    #[test]
    fn constructors_that_open_each_other_do_not_wait_for_ever() {
        let mut starts = started();
        starts.add(&[2], 1, |_| 0);
        starts.add(&[3], 5, |_| 0);
        assert_eq!(starts.step(2, 1), Step::Start(2));
        assert_eq!(starts.step(3, 5), Step::Start(3));
        // A constructor that opens its own object, and then each the other's.
        assert_eq!(starts.step(2, 1), Step::Ready);
        assert_eq!(starts.step(3, 1), Step::Wait);
        assert_eq!(starts.step(2, 5), Step::Ready);
        starts.ready(3);
        assert_eq!(starts.step(3, 1), Step::Ready);
    }

    /// The constructor of 2 opens 3, whose constructor opens 4, which needs 2.
    /// No order starts each after what it needs. With one thread, Debian 13's C
    /// library runs the constructor of 4 while that of 2 is in dlopen. Two
    /// threads get the same: 2 is in dlopen, and stays there until 3 is ready.
    #[test]
    fn a_circle_of_opens_goes_the_same_way_with_one_thread_and_with_two() {
        for other in [1, 5] {
            let mut starts = started();
            starts.add(&[2], 1, |_| 0);
            starts.add(&[3], other, |_| 0);
            assert_eq!(starts.step(2, 1), Step::Start(2));
            assert_eq!(starts.step(3, other), Step::Start(3));
            if other != 1 {
                assert_eq!(starts.step(3, 1), Step::Wait);
            }
            starts.add(&[4], other, |_| set(&[2]));
            assert_eq!(starts.step(4, other), Step::Start(4));
            if other != 1 {
                assert_eq!(starts.step(3, 1), Step::Wait);
            }
            starts.ready(4);
            assert_eq!(starts.step(4, other), Step::Ready);
            // A thread outside the circle waits for all of it.
            assert_eq!(starts.step(4, 7), Step::Wait);
            starts.ready(3);
            assert_eq!(starts.step(3, 1), Step::Ready);
            starts.ready(2);
            assert_eq!(starts.step(4, 7), Step::Ready);
        }
    }

    #[test]
    fn an_object_is_whole_when_those_that_its_symbols_are_bound_to_are() {
        let mut starts = started();
        // The constructor of 2 opens 3, which calls 2 without naming it.
        starts.add(&[2], 1, |_| 0);
        starts.offer(2, 1);
        assert_eq!(starts.step(2, 1), Step::Start(2));
        assert!(starts.is_global(2, 1) && !starts.is_global(2, 5));
        starts.bind(3, set(&[2, 3, PROGRAM]));
        starts.add(&[3], 1, |_| 0);
        starts.offer(3, 1);
        assert_eq!(starts.step(3, 1), Step::Start(3));
        starts.ready(3);
        assert_eq!(starts.step(3, 1), Step::Ready);
        starts.settle(3, 1, true);
        assert!(starts.is_global(3, 1) && !starts.is_global(3, 5));
        assert_eq!(starts.step(3, 5), Step::Wait);
        // So does one that needs it.
        starts.add(&[4], 5, |_| set(&[3]));
        assert_eq!(starts.step(4, 5), Step::Wait);
        starts.ready(2);
        assert_eq!(starts.step(3, 5), Step::Ready);
        assert!(starts.is_global(3, 5));
        assert!(starts.uses(3, 2) && starts.uses(4, 2) && !starts.uses(3, PROGRAM));
    }

    #[test]
    fn a_binding_does_not_change_the_order_in_which_a_load_starts() {
        // 4 needs 3 and 2, and 3, which starts first, calls 2 without naming it.
        let load = |starts: &mut Starts<8>| {
            starts.bind(3, set(&[2]));
            starts.add(&[3, 2, 4], 1, |object| set(&[&[][..], &[], &[2, 3]][object - 2]));
        };
        let mut starts = started();
        load(&mut starts);
        assert_eq!(starts.step(4, 1), Step::Start(3));
        // Its constructor opens it, and 2 still waits for its turn.
        assert_eq!(starts.step(3, 1), Step::Ready);
        starts.ready(3);
        // Another thread gets it once 2 is ready too.
        assert_eq!(starts.step(3, 5), Step::Start(2));
        assert_eq!(starts.step(4, 1), Step::Wait);
        starts.ready(2);
        assert_eq!(starts.step(3, 5), Step::Ready);
        assert_eq!(starts.step(4, 1), Step::Start(4));
    }

    #[test]
    fn exit_waits_for_the_constructors_of_other_threads() {
        let mut starts = started();
        assert_eq!(starts.exit(1), Exit::End);
        // Thread 5 is about to start 3, which needs the library, and then does.
        starts.add(&[3], 5, |_| set(&[LINKED]));
        assert_eq!(starts.exit(1), Exit::Wait);
        assert_eq!(starts.step(3, 5), Step::Start(3));
        assert_eq!(starts.exit(1), Exit::Wait);
        // Not when the constructor itself calls exit.
        assert_eq!(starts.exit(5), Exit::End);
        starts.ready(3);
        assert_eq!(starts.exit(1), Exit::End);
    }

    #[test]
    fn exit_ends_nothing_while_the_program_starts_in_another_thread() {
        let mut starts = Starts::<8>::new();
        starts.add(&[1, 0], 1, |object| set(&[&[LINKED][..], &[]][object]));
        assert_eq!(starts.step(PROGRAM, 1), Step::Start(LINKED));
        // The constructor waits for thread 5, which calls exit.
        assert_eq!(starts.exit(5), Exit::Leave);
        assert_eq!(starts.exit(1), Exit::End);
        starts.ready(LINKED);
        assert_eq!(starts.exit(5), Exit::Leave);
        assert_eq!(starts.step(PROGRAM, 1), Step::Start(PROGRAM));
        starts.ready(PROGRAM);
        assert_eq!(starts.exit(5), Exit::End);
    }

    #[test]
    fn exit_does_not_wait_for_a_thread_that_waits_for_the_one_that_exits() {
        let mut starts = started();
        starts.add(&[2], 1, |_| 0);
        assert_eq!(starts.step(2, 1), Step::Start(2));
        // Thread 5 opens 4, which needs 2, in the constructor of 3. Thread 7
        // waits for 3, and has 6 to start after it.
        starts.add(&[3], 5, |_| 0);
        assert_eq!(starts.step(3, 5), Step::Start(3));
        starts.add(&[4], 5, |_| set(&[2]));
        starts.add(&[6, 5], 7, |object| set(&[&[3, 6][..], &[]][object - 5]));
        assert_eq!(starts.exit(1), Exit::Wait);
        assert_eq!(starts.step(4, 5), Step::Wait);
        assert_eq!(starts.exit(1), Exit::Wait);
        assert_eq!(starts.step(5, 7), Step::Wait);
        // The constructor of 2 calls exit.
        assert_eq!(starts.exit(1), Exit::End);
    }

    #[test]
    fn other_threads_find_an_object_when_all_that_it_needs_is_ready() {
        let mut starts = started();
        // 2 and 3 need each other, and 2 starts first.
        starts.add(&[2, 3], 1, |object| set(&[5 - object]));
        starts.offer(3, 1);
        assert_eq!(starts.step(3, 1), Step::Start(2));
        let seen = |starts: &Starts<8>, thread| (0..4).filter(|&object| starts.is_global(object, thread)).count();
        assert_eq!((seen(&starts, 1), seen(&starts, 5)), (4, 2));
        starts.ready(2);
        assert_eq!(starts.step(3, 1), Step::Start(3));
        assert_eq!((seen(&starts, 1), seen(&starts, 5)), (4, 2));
        starts.ready(3);
        assert_eq!(starts.step(3, 1), Step::Ready);
        starts.settle(3, 1, true);
        assert_eq!((seen(&starts, 1), seen(&starts, 5)), (4, 4));
    }

    #[test]
    fn an_open_that_fails_leaves_the_global_scope_as_it_was() {
        let mut starts = started();
        // 3 needs 2, which is ready and local.
        starts.add(&[2], 1, |_| 0);
        assert_eq!(starts.step(2, 1), Step::Start(2));
        starts.ready(2);
        starts.add(&[3], 1, |_| set(&[2]));
        starts.offer(3, 1);
        assert_eq!(starts.step(3, 1), Step::Start(3));
        assert!(starts.is_global(2, 1) && !starts.is_global(2, 7));
        // Thread 7 forks. The open of thread 1 never returns in the child.
        starts.fork(7, 9);
        assert!((0..4).all(|object| starts.is_global(object, 9) == (object < 2)));
        starts.offer(3, 9);
        assert_eq!(starts.step(3, 9), Step::Lost);
        starts.settle(3, 9, false);
        assert!(!starts.is_global(2, 9) && !starts.is_global(3, 9));
        // By itself it opens as before.
        starts.offer(2, 9);
        assert_eq!(starts.step(2, 9), Step::Ready);
        starts.settle(2, 9, true);
        assert!(starts.is_global(2, 9) && !starts.is_global(3, 9));
    }

    #[test]
    fn a_child_of_fork_goes_on_with_the_opens_of_its_own_thread() {
        let mut starts = started();
        for (object, thread) in [(2, 5), (3, 1), (4, 1)] {
            starts.add(&[object as u8], thread, |_| 0);
            starts.offer(object, thread);
            assert_eq!(starts.step(object, thread), Step::Start(object));
        }
        // The constructor of 4 forks. That of 3 has opened 4.
        starts.fork(1, 9);
        assert!([3, 4].iter().all(|&object| starts.is_global(object, 9)) && !starts.is_global(2, 9));
        starts.ready(4);
        starts.settle(4, 9, true);
        assert!([3, 4].iter().all(|&object| starts.is_global(object, 9)) && !starts.is_global(3, 7));
    }

    #[test]
    fn a_child_of_fork_never_gets_an_object_that_another_thread_was_starting() {
        let mut starts = started();
        starts.add(&[2, 3], 1, |object| set(&[&[][..], &[2]][object - 2]));
        starts.add(&[4], 1, |_| 0);
        starts.add(&[5], 7, |_| 0);
        assert_eq!(starts.step(3, 1), Step::Start(2));
        assert_eq!(starts.step(5, 7), Step::Start(5));
        // Thread 7 forks. Its own constructor goes on in the child.
        starts.fork(7, 9);
        assert_eq!(starts.step(5, 9), Step::Ready);
        starts.ready(5);
        assert_eq!(starts.step(2, 9), Step::Lost);
        assert_eq!(starts.step(3, 9), Step::Lost);
        assert!(!starts.may_end(2, 9) && starts.may_end(5, 9));
        // Nobody had begun with this one, and the linked library is ready.
        assert_eq!(starts.step(4, 9), Step::Start(4));
        assert_eq!(starts.step(LINKED, 9), Step::Ready);
        // One that needs a lost object is lost, and exit waits for none of them.
        starts.add(&[6], 9, |_| set(&[3]));
        assert_eq!(starts.step(6, 9), Step::Lost);
        starts.ready(4);
        assert_eq!(starts.exit(10), Exit::End);
    }
}
