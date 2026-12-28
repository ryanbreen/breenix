//! The order in which the constructors and the destructors of the objects run.
//!
//! ELF gABI "Initialization and Termination Functions": an object starts after
//! those that it needs, and the objects end in the reverse order. Those that
//! `dlopen` brought in end after those that the program started with, as in
//! Debian 13's C library, so a destructor of the program can still use a
//! plug-in. Before both rules, an object ends before the objects that it uses.
//! Objects that use one another have no such order among themselves, but all
//! end before what they use.
//!
//! An object uses those that it names as its dependencies, and the objects of
//! `dlopen` that its symbols are bound to, whether it names them or not. Those
//! that came with the program count only when it names them: Debian 13's C
//! library ends them before the objects of `dlopen` all the same.

/// A set of objects, by slot.
pub type Set = u128;

pub struct Order<const N: usize> {
    /// Every object. Those of one load stand in the order in which they start,
    /// and in `ends` in the reverse.
    starts: [u8; N],
    ends: [u8; N],
    count: usize,
    /// How many came with the program. They have the first slots.
    initial: usize,
    /// Those whose constructors have begun, and whose destructors have not.
    started: Set,
    /// Those that `finish` found started and `end` has not given yet.
    due: Set,
    /// For each object, itself and all that it uses, directly or not.
    uses: [Set; N],
}

impl<const N: usize> Order<N> {
    pub const fn new() -> Self {
        Self { starts: [0; N], ends: [0; N], count: 0, initial: 0, started: 0, due: 0, uses: [0; N] }
    }

    /// Note the objects that the symbols of `object` are bound to, before `add`.
    pub fn bind(&mut self, object: usize, to: Set) {
        self.uses[object] = to;
    }

    /// Add the objects of one load, in the order in which they start. `needs`
    /// gives the objects that an object names as its dependencies.
    pub fn add(&mut self, load: &[u8], needs: impl Fn(usize) -> Set) {
        for &object in load {
            let object = usize::from(object);
            let bound = self.uses[object] >> self.initial << self.initial;
            let direct = needs(object) | bound | 1 << object;
            // What an earlier load brought in leads to nothing of this one.
            let earlier = self.starts[..self.count].iter().filter(|&&other| direct >> other & 1 != 0);
            self.uses[object] = earlier.fold(direct, |uses, &other| uses | self.uses[usize::from(other)]);
        }
        for &via in load {
            for &object in load {
                if self.uses[usize::from(object)] >> via & 1 != 0 {
                    self.uses[usize::from(object)] |= self.uses[usize::from(via)];
                }
            }
        }
        let end = self.count + load.len();
        self.starts[self.count..end].copy_from_slice(load);
        self.ends[self.count..end].copy_from_slice(load);
        self.ends[self.count..end].reverse();
        self.count = end;
        if self.initial == 0 {
            self.initial = end;
        }
    }

    /// Take the next object of `group` whose constructors have not begun. An open
    /// calls this until nothing is left. What it takes leaves `group`, so it starts
    /// nothing twice. What it found started stays, and starts again if it ends meanwhile.
    pub fn start(&mut self, group: &mut Set) -> Option<usize> {
        let waiting = *group & !self.started;
        let next = *self.starts[..self.count].iter().find(|&&object| waiting >> object & 1 != 0)?;
        *group &= !(1 << next);
        self.started |= 1 << next;
        Some(usize::from(next))
    }

    pub fn has_started(&self, object: usize) -> bool {
        self.started >> object & 1 != 0
    }

    /// The program ends. The destructors of each object whose constructors have
    /// begun are due now, and those of one that starts later never are.
    pub fn finish(&mut self) {
        self.due = self.started;
    }

    /// Take the next object whose destructors are due. A later open starts it
    /// again, and it does not end again, as in Debian 13's C library.
    pub fn end(&mut self) -> Option<usize> {
        let is_due = |object: usize| self.due >> object & 1 != 0;
        let uses = |object: usize, other: usize| self.uses[object] >> other & 1 != 0;
        let next = self.ends[..self.count].iter().map(|&object| usize::from(object)).find(|&object| {
            is_due(object) && !(0..N).any(|other| is_due(other) && uses(other, object) && !uses(object, other))
        })?;
        self.due &= !(1 << next);
        self.started &= !(1 << next);
        Some(next)
    }
}

#[cfg(test)]
mod tests {
    use super::{Order, Set};
    use std::string::String;

    /// The objects, named by letters, that the first of each pair leads to.
    fn to(pairs: &[&str], from: usize) -> Set {
        pairs.iter().filter(|pair| usize::from(pair.as_bytes()[0]) == from).fold(0, |set, pair| set | 1 << pair.as_bytes()[1])
    }

    /// Add a load where each pair of `needs` names a dependency, and the symbols
    /// of the first of each pair of `bound` are bound to the second.
    fn add(order: &mut Order<128>, load: &str, needs: &[&str], bound: &[&str]) {
        load.bytes().for_each(|object| order.bind(object.into(), to(bound, object.into())));
        order.add(load.as_bytes(), |object| to(needs, object));
    }

    fn letters(next: impl FnMut() -> Option<usize>) -> String {
        core::iter::from_fn(next).map(|object| char::from(object as u8)).collect()
    }

    fn starts(order: &mut Order<128>, mut group: Set) -> impl FnMut() -> Option<usize> + '_ {
        move || order.start(&mut group)
    }

    /// Start each load, and end them all.
    fn ends_bound(loads: &[&str], needs: &[&str], bound: &[&str]) -> String {
        let mut order = Order::new();
        for load in loads {
            add(&mut order, load, needs, bound);
            assert_eq!(letters(starts(&mut order, Set::MAX)), *load);
        }
        order.finish();
        letters(|| order.end())
    }

    fn ends(loads: &[&str], needs: &[&str]) -> String {
        ends_bound(loads, needs, &[])
    }

    /// The same programs, built with Debian 13's compiler and C library, ended
    /// their objects in these orders. There `y` started before `x`.
    #[test]
    fn objects_end_in_the_order_of_debian() {
        let program = ["px", "py"];
        assert_eq!(ends(&["yxp", "o"], &program), "pxyo");
        assert_eq!(ends(&["yxp", "q"], &["px", "py", "qx"]), "pyqx");
        assert_eq!(ends(&["yxp", "o", "q"], &["px", "py", "qx"]), "pyoqx");
        assert_eq!(ends(&["yxp", "or"], &["px", "py", "ro"]), "pxyro");
        assert_eq!(ends(&["xyzp", "o"], &["pz", "py", "zx"]), "pzyxo");
    }

    /// Here `b` calls `a` and does not name it as a dependency. Debian's orders again.
    #[test]
    fn an_object_ends_before_one_that_its_symbols_are_bound_to() {
        assert_eq!(ends_bound(&["p", "a", "b"], &[], &["ba"]), "pba");
        let needs = ["ra", "rb"];
        assert_eq!(ends_bound(&["p", "bar"], &needs, &["ba"]), "prba");
        assert_eq!(ends_bound(&["p", "abr"], &needs, &["ba"]), "prba");
        // c uses a by way of b.
        assert_eq!(ends_bound(&["p", "a", "b", "c"], &["cb"], &["ba"]), "pcba");
        // 1 came with the program, which is 0. It counts only for 3, which names it.
        let mut order = Order::<4>::new();
        order.add(&[1, 0], |_| 0);
        for (object, needs) in [(2, 0), (3, 1 << 1)] {
            order.bind(object, 1 << 1);
            order.add(&[object as u8], |_| needs);
        }
        let mut all = Set::MAX;
        while order.start(&mut all).is_some() {}
        order.finish();
        assert_eq!([order.end(), order.end(), order.end(), order.end()], [Some(0), Some(2), Some(3), Some(1)]);
    }

    /// Debian ends x last here too. Among a and b no order is right.
    #[test]
    fn objects_that_need_one_another_end_before_what_they_need() {
        let needs = ["px", "ab", "ba", "ax"];
        assert_eq!(ends(&["xp", "ba"], &needs), "pabx");
        assert_eq!(ends(&["xp", "ab"], &needs), "pbax");
        // c is needed through a, which needs it only by way of x.
        assert_eq!(ends(&["cxp", "ba"], &["px", "ab", "ba", "ax", "xc"]), "pabxc");
        assert_eq!(ends(&["abp"], &["pa", "ab", "ba"]), "pba");
    }

    /// Opens in constructors: that of a opens b, which needs y of the load that
    /// is still starting, and that of b opens c, which needs a.
    #[test]
    fn an_open_starts_what_has_not_begun_and_only_what_it_needs() {
        let group = |letters: &str| letters.bytes().fold(0, |set, object| set | 1 << object);
        let mut order = Order::new();
        add(&mut order, "p", &[], &[]);
        assert_eq!(letters(starts(&mut order, group("p"))), "p");
        add(&mut order, "ayr", &["ra", "ry"], &[]);
        assert_eq!(order.start(&mut group("ayr")), Some(b'a'.into()));
        assert!(order.has_started(b'a'.into()) && !order.has_started(b'y'.into()));
        add(&mut order, "b", &["by"], &[]);
        assert_eq!(letters(starts(&mut order, group("by"))), "yb");
        add(&mut order, "c", &["ca"], &[]);
        assert_eq!(letters(starts(&mut order, group("ca"))), "c");
        // The constructor of c called exit, so r never started and does not end.
        order.finish();
        assert_eq!(letters(|| order.end()), "pbyca");
    }

    /// Another thread, or a destructor, opens b while the objects end. b uses x,
    /// and neither keeps x from its end nor ends itself. Debian does the same.
    #[test]
    fn an_object_that_starts_after_the_exit_does_not_end() {
        let mut order = Order::new();
        add(&mut order, "xp", &["px"], &[]);
        assert_eq!(letters(starts(&mut order, Set::MAX)), "xp");
        order.finish();
        assert_eq!(order.end(), Some(b'p'.into()));
        add(&mut order, "b", &["bx"], &[]);
        assert_eq!(letters(starts(&mut order, 1 << b'b' | 1 << b'x')), "b");
        assert_eq!(letters(|| order.end()), "x");
    }

    /// q needs e, which needs d. While d ends, after e, its destructor opens q.
    /// Debian starts d and e again, and ends none of the three.
    #[test]
    fn an_open_starts_what_has_ended_again() {
        let mut order = Order::new();
        add(&mut order, "dep", &["pe", "ed"], &[]);
        assert_eq!(letters(starts(&mut order, Set::MAX)), "dep");
        order.finish();
        assert_eq!(letters(|| order.end()), "ped");
        add(&mut order, "q", &["qe"], &[]);
        assert_eq!(letters(starts(&mut order, 1 << b'd' | 1 << b'e' | 1 << b'q')), "deq");
        assert_eq!(order.end(), None);
    }

    /// While the program exits, another thread opens q, which needs a and the new
    /// b, and a ends while b starts. Debian starts a again when q names it before b.
    #[test]
    fn an_open_starts_again_what_ends_beside_it() {
        let mut order = Order::new();
        add(&mut order, "p", &[], &[]);
        add(&mut order, "a", &[], &[]);
        assert_eq!(letters(starts(&mut order, Set::MAX)), "pa");
        order.finish();
        assert_eq!(order.end(), Some(b'p'.into()));
        add(&mut order, "bq", &["qa", "qb"], &[]);
        let mut group = 1 << b'a' | 1 << b'b' | 1 << b'q';
        assert_eq!(order.start(&mut group), Some(b'b'.into()));
        assert_eq!(order.end(), Some(b'a'.into()));
        assert_eq!(letters(starts(&mut order, group)), "aq");
        assert_eq!(order.end(), None);
    }

    /// Another thread exits while the constructors of p, the program, run.
    #[test]
    fn an_exit_beside_the_startup_starts_nothing_again() {
        let mut order = Order::new();
        add(&mut order, "xp", &["px"], &[]);
        let mut group = Set::MAX;
        assert_eq!([order.start(&mut group), order.start(&mut group)], [Some(b'x'.into()), Some(b'p'.into())]);
        order.finish();
        assert_eq!(letters(|| order.end()), "px");
        assert_eq!(order.start(&mut group), None);
    }
}
