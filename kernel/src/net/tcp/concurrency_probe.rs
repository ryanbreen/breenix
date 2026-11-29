//! Fixed-interleaving hooks and lock observations for the TCP host fixtures.

use core::cell::RefCell;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Lock(pub &'static str, pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Event {
    LastDrain(u16),
    ReceiveRead(u16),
    ChildReady(u16),
    BeforeOutput(u16),
    Prepared(u16),
    Submit(u16),
    WireOutput(u16),
    Retired(u16),
    /// An output owner finished its run and still holds the claim.
    Releasing(u16),
    /// An arrival found state busy and is about to enter the backlog.
    Contended(u16),
}

type Hook = std::rc::Rc<dyn Fn(Event)>;

std::thread_local! {
    static HELD: RefCell<Vec<Lock>> = const { RefCell::new(Vec::new()) };
    static HOOK: RefCell<Option<Hook>> = const { RefCell::new(None) };
}

pub(super) struct Held(Lock);

pub(super) fn acquire(lock: Lock) -> Held {
    assert!(
        crate::interrupts_masked(),
        "{lock:?} acquired with interrupts enabled"
    );
    HELD.with_borrow_mut(|held| {
        if let Some(&previous) = held.last() {
            let allowed = match (previous, lock) {
                (Lock("state", a), Lock("backlog", b)) => a == b,
                (Lock("bind", a), Lock("bind", b))
                | (Lock("listener", a), Lock("listener", b))
                | (Lock("established", a), Lock("established", b)) => a < b,
                (Lock("bind", _), Lock("listener" | "established", _))
                | (Lock("listener", _), Lock("established", _)) => true,
                _ => false,
            };
            assert!(allowed, "acquiring {lock:?} while holding {held:?}");
        }
        held.push(lock);
    });
    Held(lock)
}

impl Drop for Held {
    fn drop(&mut self) {
        HELD.with_borrow_mut(|held| {
            if held.last() == Some(&self.0) {
                held.pop();
            } else {
                // The handoff unlocks state with its backlog gate still held.
                assert!(
                    matches!(held.as_slice(), [Lock("state", a), Lock("backlog", b)] if a == b)
                );
                assert_eq!(held.remove(0), self.0);
            }
        });
    }
}

pub(crate) fn held() -> Vec<Lock> {
    HELD.with_borrow(Clone::clone)
}

pub(crate) fn event(event: Event) {
    let hook = HOOK.with_borrow(Clone::clone);
    if let Some(hook) = hook {
        hook(event);
    }
}

pub(crate) fn with_hook<R>(hook: impl Fn(Event) + 'static, run: impl FnOnce() -> R) -> R {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            HOOK.take();
        }
    }
    assert!(HOOK.replace(Some(std::rc::Rc::new(hook))).is_none());
    let _reset = Reset;
    run()
}
