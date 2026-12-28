//! Which loaded objects are ready, and which thread makes them so.
//!
//! No lock is held while a constructor runs, because it can wait for a thread
//! that opens, looks up, or unwinds. In its place each object has a state. An
//! open waits only for the objects that it needs, and starts those that nobody
//! has started. Until an object and all that it needs are ready, a global
//! lookup finds it only in the thread that loads or starts it.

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
    /// The object that this thread waits for, while this one is starting.
    waits_for: Option<u8>,
    /// Itself, and all that it needs, directly or not.
    needs: Set,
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

pub struct Starts<const N: usize> {
    objects: [Object; N],
    /// Every object. Those of one load stand in the order in which they start.
    order: [u8; N],
    count: usize,
    /// How many came with the program. Its own symbols are bound to them, so
    /// lookups find them from the beginning.
    initial: usize,
    unready: usize,
}

impl<const N: usize> Starts<N> {
    pub const fn new() -> Self {
        Self {
            objects: [Object { state: State::Loaded, thread: 0, waits_for: None, needs: 0 }; N],
            order: [0; N],
            count: 0,
            initial: 0,
            unready: 0,
        }
    }

    /// Add the objects of one load, in the order in which they start. `needs`
    /// gives the objects that an object names as its dependencies.
    pub fn add(&mut self, load: &[u8], thread: u64, needs: impl Fn(usize) -> Set) {
        for &object in load {
            self.order[self.count] = object;
            self.count += 1;
            let object = usize::from(object);
            self.objects[object].thread = thread;
            self.objects[object].needs = needs(object) | 1 << object;
        }
        for &via in load {
            let through = self.objects[usize::from(via)].needs;
            for &object in load {
                let needs = &mut self.objects[usize::from(object)].needs;
                if *needs >> via & 1 != 0 {
                    *needs |= through;
                }
            }
        }
        // What an earlier load brought in needs nothing of this one.
        for &object in load {
            let needs = self.objects[usize::from(object)].needs;
            for &earlier in &self.order[..self.count - load.len()] {
                if needs >> earlier & 1 != 0 {
                    self.objects[usize::from(object)].needs |= self.objects[usize::from(earlier)].needs;
                }
            }
        }
        if self.initial == 0 {
            self.initial = self.count;
        }
        self.unready += load.len();
    }

    /// Whether `object` needs `other`, directly or not.
    pub fn needs(&self, object: usize, other: usize) -> bool {
        self.objects[object].needs >> other & 1 != 0
    }

    fn all(&self, needs: Set, is: impl Fn(&Object) -> bool) -> bool {
        (0..N).all(|object| needs >> object & 1 == 0 || is(&self.objects[object]))
    }

    /// The next thing that `thread` does to make `root` ready.
    pub fn step(&mut self, root: usize, thread: u64) -> Step {
        if self.unready == 0 {
            return Step::Ready;
        }
        self.waits(thread, None);
        let needs = self.objects[root].needs;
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
            if needs >> object & 1 == 0 {
                continue;
            }
            match self.objects[object].state {
                State::Loaded => {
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

    /// Whether `object` becomes ready only after a constructor of `thread` returns.
    fn waits_on(&self, mut object: usize, thread: u64) -> bool {
        for _ in 0..N {
            let entry = &self.objects[object];
            if entry.state != State::Starting {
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

    /// Note what the constructors that `thread` runs wait for.
    fn waits(&mut self, thread: u64, object: Option<u8>) {
        for entry in &mut self.objects {
            if entry.state == State::Starting && entry.thread == thread {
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
        !self.all(self.objects[object].needs, |entry| entry.state != State::Lost)
    }

    pub fn all_ready(&self) -> bool {
        self.unready == 0
    }

    /// Whether a global lookup of `thread` may find `object`.
    pub fn is_visible(&self, object: usize, thread: u64) -> bool {
        self.unready == 0
            || object < self.initial
            || self.objects[object].thread == thread
            || self.all(self.objects[object].needs, |entry| entry.state == State::Ready)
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
    }
}

#[cfg(test)]
mod tests {
    use super::{Set, Starts, Step};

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

    #[test]
    fn other_threads_find_an_object_when_all_that_it_needs_is_ready() {
        let mut starts = started();
        // 2 and 3 need each other, and 2 starts first.
        starts.add(&[2, 3], 1, |object| set(&[5 - object]));
        assert_eq!(starts.step(3, 1), Step::Start(2));
        let seen = |starts: &Starts<8>, thread| (0..4).filter(|&object| starts.is_visible(object, thread)).count();
        assert_eq!((seen(&starts, 1), seen(&starts, 5)), (4, 2));
        starts.ready(2);
        assert_eq!(starts.step(3, 1), Step::Start(3));
        assert_eq!((seen(&starts, 1), seen(&starts, 5)), (4, 2));
        starts.ready(3);
        assert_eq!((seen(&starts, 1), seen(&starts, 5)), (4, 4));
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
        assert!(!starts.is_visible(2, 9) && !starts.is_visible(3, 9));
        assert!(!starts.may_end(2, 9) && starts.may_end(5, 9));
        // Nobody had begun with this one, and the linked library is ready.
        assert_eq!(starts.step(4, 9), Step::Start(4));
        assert_eq!(starts.step(LINKED, 9), Step::Ready);
        // One that needs a lost object is lost, and hidden from its own thread.
        starts.add(&[6], 9, |_| set(&[3]));
        assert_eq!(starts.step(6, 9), Step::Lost);
        assert!(!starts.is_visible(6, 9));
    }
}
