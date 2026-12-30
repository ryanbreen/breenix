//! A ruleset that is replaced while packets run it.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;

use crate::snapshot::Snapshot;

static ALIVE: AtomicUsize = AtomicUsize::new(0);

/// Two halves that are always the same while it is there.
struct Pair(AtomicUsize, AtomicUsize);

impl Pair {
    fn new(value: usize) -> Arc<Self> {
        ALIVE.fetch_add(1, Ordering::SeqCst);
        Arc::new(Self(AtomicUsize::new(value), AtomicUsize::new(value)))
    }
}

impl Drop for Pair {
    fn drop(&mut self) {
        self.1.store(usize::MAX, Ordering::SeqCst);
        ALIVE.fetch_sub(1, Ordering::SeqCst);
    }
}

#[test]
fn nobody_reads_what_is_given_up() {
    static VALUE: Snapshot<Pair, 4> = Snapshot::new();
    let (done, reads) = (AtomicBool::new(false), AtomicUsize::new(0));
    std::thread::scope(|scope| {
        let readers: Vec<_> = (0..6)
            .map(|reader| {
                let (done, reads) = (&done, &reads);
                scope.spawn(move || {
                    let mut last = 0;
                    while !done.load(Ordering::Relaxed) {
                        let read = |pair: &Pair| {
                            let first = pair.0.load(Ordering::Relaxed);
                            std::hint::spin_loop();
                            (first, pair.1.load(Ordering::Relaxed))
                        };
                        if let Some((first, second)) = VALUE.read(reader, read) {
                            assert_eq!(first, second);
                            assert!(first >= last);
                            last = first;
                            reads.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                })
            })
            .collect();
        let mut value = 0;
        while value < 2000 || reads.load(Ordering::Relaxed) < 100_000 {
            value += 1;
            let old = VALUE.replace(Some(Pair::new(value)), &std::hint::spin_loop);
            assert_eq!(old.map(|old| old.0.load(Ordering::Relaxed)), (value > 1).then_some(value - 1));
        }
        done.store(true, Ordering::Relaxed);
        readers.into_iter().for_each(|reader| reader.join().unwrap());
    });
    assert!(VALUE.replace(None, &|| ()).is_some());
    assert_eq!((VALUE.read(0, |_| ()), ALIVE.load(Ordering::SeqCst)), (None, 0));
}
