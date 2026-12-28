//! The order in which exit runs the destructors of the loaded objects.
//!
//! ELF gABI "Initialization and Termination Functions": the reverse of the
//! order in which the objects started. Objects that `dlopen` brought in come
//! after those that the program started with, as in Debian 13's C library, so a
//! destructor of the program can still use a plug-in. Before both rules, an
//! object ends before the objects that it uses (`start.rs`). Objects that use one
//! another have no such order among themselves, but all end before what they use.

pub struct Finish<const N: usize> {
    order: [u8; N],
    count: usize,
    started: [bool; N],
}

impl<const N: usize> Finish<N> {
    pub const fn new() -> Self {
        Self {
            order: [0; N],
            count: 0,
            started: [false; N],
        }
    }

    /// Add the objects of one load, in the order in which they will start.
    pub fn add(&mut self, load: &[u8]) {
        for &object in load.iter().rev() {
            self.order[self.count] = object;
            self.count += 1;
        }
    }

    /// The constructors of `object` begin, so its destructors are due.
    pub fn start(&mut self, object: usize) {
        self.started[object] = true;
    }

    /// Take the next object that has started and is `ready`. `uses` says
    /// whether its first object uses its second, directly or not.
    pub fn next(
        &mut self,
        ready: impl Fn(usize) -> bool,
        uses: impl Fn(usize, usize) -> bool,
    ) -> Option<usize> {
        let due = self.order[..self.count]
            .iter()
            .map(|&object| usize::from(object))
            .filter(|&object| self.started[object] && ready(object));
        let next = due.clone().find(|&object| {
            !due.clone().any(|other| uses(other, object) && !uses(object, other))
        })?;
        self.started[next] = false;
        Some(next)
    }
}

#[cfg(test)]
mod tests {
    use super::Finish;
    use crate::start::Starts;
    use std::string::String;

    /// Start each load, whose objects are named by letters, and end them all.
    fn ends(loads: &[&str], needs: &[&str]) -> String {
        ends_bound(loads, needs, &[])
    }

    /// The same, where the symbols of the first of each pair of `bound` are
    /// bound to the second.
    fn ends_bound(loads: &[&str], needs: &[&str], bound: &[&str]) -> String {
        let mut finish = Finish::<128>::new();
        for load in loads {
            finish.add(load.as_bytes());
            load.bytes().for_each(|object| finish.start(object.into()));
        }
        let to = |pairs: &[&str], a: usize| {
            pairs.iter().filter(|pair| usize::from(pair.as_bytes()[0]) == a).fold(0, |set, pair| set | 1 << pair.as_bytes()[1])
        };
        // As the loader does it: the objects of a load with all that they use.
        let mut starts = Starts::<128>::new();
        for load in loads {
            load.bytes().for_each(|a| starts.bind(a.into(), to(bound, a.into())));
            starts.add(load.as_bytes(), 1, |a| to(needs, a));
        }
        core::iter::from_fn(|| finish.next(|_| true, |a, b| starts.uses(a, b)))
            .map(|object| char::from(object as u8))
            .collect()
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
    }

    /// Debian ends x last here too. Among a and b no order is right.
    #[test]
    fn objects_that_need_one_another_end_before_what_they_need() {
        let needs = ["px", "ab", "ba", "ax"];
        assert_eq!(ends(&["xp", "ba"], &needs), "pabx");
        assert_eq!(ends(&["xp", "ab"], &needs), "pbax");
        // c is needed through a, which needs it only by way of x.
        assert_eq!(ends(&["cxp", "ba"], &["px", "ab", "ba", "ax", "xc"]), "pabxc");
    }

    #[test]
    fn every_started_object_ends_once() {
        // a and b need each other.
        assert_eq!(ends(&["abp"], &["pa", "ab", "ba"]), "pba");
        let mut finish = Finish::<4>::new();
        finish.add(&[2, 1, 0]);
        // The constructor of 1 called exit, so 0 never started.
        finish.start(2);
        finish.start(1);
        assert_eq!(finish.next(|object| object != 1, |a, b| (a, b) == (1, 2)), Some(2));
        assert_eq!(finish.next(|_| true, |_, _| false), Some(1));
        assert_eq!(finish.next(|_| true, |_, _| false), None);
    }
}
