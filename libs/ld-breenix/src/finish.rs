//! The order in which exit runs the destructors of the loaded objects.
//!
//! ELF gABI "Initialization and Termination Functions": the reverse of the
//! order in which the objects started. Objects that `dlopen` brought in come
//! after those that the program started with, as in Debian 13's C library, so a
//! destructor of the program can still use a plug-in. Before both rules, an
//! object ends before the objects that it needs.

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

    /// Take the next object that has started and is `ready`. `needs` says
    /// whether its first object depends on its second.
    pub fn next(
        &mut self,
        ready: impl Fn(usize) -> bool,
        needs: impl Fn(usize, usize) -> bool,
    ) -> Option<usize> {
        let mut due = self.order[..self.count]
            .iter()
            .map(|&object| usize::from(object))
            .filter(|&object| self.started[object] && ready(object));
        // Objects that need one another have no first, so load order decides.
        let first = due.clone().next()?;
        let next = due
            .find(|&object| {
                !(0..N).any(|other| other != object && self.started[other] && needs(other, object))
            })
            .unwrap_or(first);
        self.started[next] = false;
        Some(next)
    }
}

#[cfg(test)]
mod tests {
    use super::Finish;
    use std::string::String;

    /// Start each load, whose objects are named by letters, and end them all.
    fn ends(loads: &[&str], needs: &[&str]) -> String {
        let mut finish = Finish::<128>::new();
        for load in loads {
            finish.add(load.as_bytes());
            load.bytes().for_each(|object| finish.start(object.into()));
        }
        let edge = |a: usize, b: usize| needs.contains(&core::str::from_utf8(&[a as u8, b as u8]).unwrap());
        core::iter::from_fn(|| finish.next(|_| true, edge))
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
