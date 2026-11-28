#[path = "../../../kernel/src/gpu/gk208/lock.rs"]
mod lock;

static SESSION: lock::Mutex<Option<()>> = lock::Mutex::new(None);
static PRAMIN: lock::Mutex<()> = lock::Mutex::new(());

mod gpu {
    pub mod panic {
        use std::cell::Cell;

        thread_local! { static DEPTH: Cell<u32> = const { Cell::new(0) }; }

        pub fn depth() -> u32 {
            DEPTH.with(Cell::get)
        }

        pub(crate) struct Access;
        impl Access {
            pub(crate) fn enter() -> Self {
                DEPTH.with(|count| count.set(count.get() + 1));
                Self
            }
        }

        impl Drop for Access {
            fn drop(&mut self) {
                DEPTH.with(|count| count.set(count.get().checked_sub(1).unwrap()));
            }
        }
    }
}

#[test]
fn native_owners_hold_access_across_nesting_and_early_return() {
    use gpu::panic::{depth, Access};

    let early = || -> Result<(), ()> {
        let mut session = SESSION.lock();
        assert_eq!(depth(), 2);
        *session = Some(());
        {
            let _pramin = PRAMIN.lock();
            assert_eq!(depth(), 3);
        }
        assert_eq!(depth(), 2);
        Err(())
    };
    {
        let _outer = Access::enter();
        assert_eq!(early(), Err(()));
        assert_eq!(depth(), 1);
    }
    assert_eq!(depth(), 0);
    {
        let session = SESSION.lock();
        assert_eq!(depth(), 1);
        assert_eq!(*session, Some(()));
    }
    assert_eq!(depth(), 0);
}
