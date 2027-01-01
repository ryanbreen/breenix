extern crate alloc;

#[allow(dead_code)]
#[path = "../kernel/src/syscall/errno.rs"]
mod kernel_errno;

mod syscall {
    pub mod errno {
        pub use crate::kernel_errno::*;
    }
}

#[path = "../kernel/src/fs/lock_rows.rs"]
mod lock_rows;
#[path = "../kernel/src/fs/flock_table.rs"]
mod table;

mod flock_table {
    use super::syscall::errno::EAGAIN as EWOULDBLOCK;
    use super::table::{listing, Attempt, LockTable, Mode};
    use std::sync::Arc;

    /// The mode and the process of each lock that is held, and of each that is waited for.
    fn listed(table: &LockTable<()>) -> [Vec<(Mode, u64)>; 2] {
        let (held, asleep) = listing(|part| part(table)).unwrap();
        [held, asleep].map(|rows| rows.iter().map(|one| (one.mode, one.pid)).collect())
    }

    #[test]
    fn exclusive_excludes_shared_until_unlock() {
        let first = Arc::new(());
        let second = Arc::new(());
        let first_owner = Arc::downgrade(&first);
        let second_owner = Arc::downgrade(&second);
        let mut table = LockTable::new();

        assert_eq!(table.try_lock(&first_owner, Mode::Exclusive, false, 11), Ok(Attempt::Acquired));
        assert_eq!(table.try_lock(&second_owner, Mode::Shared, false, 22), Ok(Attempt::Blocked));
        assert!(table.unlock(first_owner.as_ptr()));
        assert_eq!(table.try_lock(&second_owner, Mode::Shared, false, 22), Ok(Attempt::Acquired));
    }

    #[test]
    fn nb_returns_ewouldblock() {
        let upgrader = Arc::new(());
        let other = Arc::new(());
        let upgrader_owner = Arc::downgrade(&upgrader);
        let other_owner = Arc::downgrade(&other);
        let mut table = LockTable::new();

        assert_eq!(table.try_lock(&upgrader_owner, Mode::Shared, true, 11), Ok(Attempt::Acquired));
        assert_eq!(table.try_lock(&other_owner, Mode::Shared, true, 22), Ok(Attempt::Acquired));
        assert_eq!(table.try_lock(&upgrader_owner, Mode::Exclusive, true, 11), Ok(Attempt::Released));
        assert_eq!(table.try_lock(&upgrader_owner, Mode::Exclusive, true, 11), Err(EWOULDBLOCK));
        assert!(table.unlock(other_owner.as_ptr()));
        assert_eq!(table.try_lock(&other_owner, Mode::Exclusive, true, 22), Ok(Attempt::Acquired));
    }

    #[test]
    fn last_close_releases() {
        let original = Arc::new(());
        let duplicate = original.clone();
        let inherited = original.clone();
        let other = Arc::new(());
        let owner = Arc::downgrade(&original);
        let other_owner = Arc::downgrade(&other);
        let mut table = LockTable::new();

        assert_eq!(table.try_lock(&owner, Mode::Exclusive, false, 11), Ok(Attempt::Acquired));
        drop(original);
        drop(duplicate);
        assert_eq!(table.try_lock(&other_owner, Mode::Exclusive, true, 22), Err(EWOULDBLOCK));
        assert_eq!(listed(&table), [vec![(Mode::Exclusive, 11)], vec![]]);
        drop(inherited);
        assert_eq!(listed(&table), [vec![], vec![]]);
        assert_eq!(table.try_lock(&other_owner, Mode::Exclusive, true, 22), Ok(Attempt::Acquired));
    }

    #[test]
    fn a_sleeper_is_listed_while_something_is_in_its_way() {
        let (first, second) = (Arc::new(()), Arc::new(()));
        let (first_owner, second_owner) = (Arc::downgrade(&first), Arc::downgrade(&second));
        let mut table = LockTable::new();
        let listed = |table: &LockTable<()>| listed(table)[1].clone();

        assert_eq!(table.try_lock(&first_owner, Mode::Shared, false, 11), Ok(Attempt::Acquired));
        table.sleeps(220, 22, &second_owner, Mode::Exclusive);
        assert_eq!(listed(&table), [(Mode::Exclusive, 22)]);
        assert!(table.unlock(first_owner.as_ptr()));
        assert_eq!(listed(&table), []);
        assert_eq!(table.try_lock(&first_owner, Mode::Exclusive, false, 11), Ok(Attempt::Acquired));
        assert_eq!(listed(&table).len(), 1);
        table.woke(220);
        assert_eq!(listed(&table), []);
    }

    /// 600 holders and 600 sleepers are copied 256 at a time, and compared after that.
    #[test]
    fn a_long_list_is_copied_in_parts() {
        let owners: Vec<Arc<()>> = (0..1200).map(|_| Arc::new(())).collect();
        let mut table = LockTable::new();
        for (pid, owner) in (0..).zip(&owners[..600]) {
            assert_eq!(table.try_lock(&Arc::downgrade(owner), Mode::Shared, false, pid), Ok(Attempt::Acquired));
        }
        for (pid, owner) in (600..).zip(&owners[600..]) {
            let mode = if pid % 2 == 0 { Mode::Exclusive } else { Mode::Shared };
            table.sleeps(pid, pid, &Arc::downgrade(owner), mode);
        }
        // Another thread of 600 has the lock by now, and the last holder is gone.
        assert_eq!(table.try_lock(&Arc::downgrade(&owners[600]), Mode::Shared, false, 600), Ok(Attempt::Acquired));
        assert!(table.unlock(Arc::as_ptr(&owners[599])));
        let mut holds = 0;
        let (held, asleep) = listing(|part| { holds += 1; part(&table) }).unwrap();
        assert!(held.iter().map(|one| one.pid).eq((0..599).chain([600])));
        assert!(asleep.iter().map(|one| one.pid).eq((602..1200).step_by(2)));
        assert_eq!(holds, 6);
    }

    #[test]
    fn shared_holders_coexist() {
        let first = Arc::new(());
        let second = Arc::new(());
        let first_owner = Arc::downgrade(&first);
        let second_owner = Arc::downgrade(&second);
        let mut table = LockTable::new();

        assert_eq!(table.try_lock(&first_owner, Mode::Shared, false, 11), Ok(Attempt::Acquired));
        assert_eq!(table.try_lock(&second_owner, Mode::Shared, false, 22), Ok(Attempt::Acquired));
        assert_eq!(table.try_lock(&second_owner, Mode::Shared, false, 22), Ok(Attempt::Acquired));
        assert!(!table.should_wait(&second_owner, Mode::Shared));
        assert!(table.unlock(second_owner.as_ptr()));
        assert!(!table.unlock(second_owner.as_ptr()));
        assert!(table.unlock(first_owner.as_ptr()));
    }
}
