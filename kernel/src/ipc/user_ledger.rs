//! What each user holds of a kernel resource that all users share: the pages of
//! pipes (pipe(7)), and the descriptors in flight over Unix sockets (unix(7)).
//!
//! A user is a real user ID, as on Linux. What is held stays charged to the one
//! who took it, whoever has it later, until its `UserCharge` drops. The lock is a
//! leaf, and only the first charge of a user allocates, so a charge may shrink,
//! grow, and end under any lock.

use crate::fs::attrs::Kuid;
use crate::irq_safe_mutex::IrqSafeMutex;
use alloc::vec::Vec;

/// One resource's totals: a row for each user who holds some of it.
pub struct UserLedger(IrqSafeMutex<Vec<(Kuid, usize)>>);

impl UserLedger {
    pub const fn new() -> Self {
        Self(IrqSafeMutex::new(Vec::new()))
    }

    /// Charge `amount` to `uid`, if `admit` agrees to the user's total with it.
    pub fn charge(
        &'static self,
        uid: Kuid,
        amount: usize,
        admit: impl FnOnce(usize) -> bool,
    ) -> Result<UserCharge, Refused> {
        let mut rows = self.0.lock();
        let at = rows.iter().position(|row| row.0 == uid);
        let total = at.map_or(0, |at| rows[at].1) + amount;
        if !admit(total) {
            return Err(Refused::Limit);
        }
        match at {
            Some(at) => rows[at].1 = total,
            None => {
                rows.try_reserve(1).map_err(|_| Refused::Memory)?;
                rows.push((uid, total));
            }
        }
        Ok(UserCharge { ledger: self, uid, amount })
    }
}

/// Why nothing was charged.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refused {
    /// `admit` said no.
    Limit,
    /// There is no memory for the user's row.
    Memory,
}

/// An amount charged to a user until this drops.
pub struct UserCharge {
    ledger: &'static UserLedger,
    uid: Kuid,
    amount: usize,
}

impl UserCharge {
    /// Charge `amount` instead, if `admit` agrees to the user's total with it.
    pub fn change(&mut self, amount: usize, admit: impl FnOnce(usize) -> bool) -> bool {
        let mut rows = self.ledger.0.lock();
        let Some(row) = rows.iter_mut().find(|row| row.0 == self.uid) else {
            return false;
        };
        let total = row.1 - self.amount + amount;
        let admitted = admit(total);
        if admitted {
            row.1 = total;
            self.amount = amount;
        }
        admitted
    }
}

impl Drop for UserCharge {
    fn drop(&mut self) {
        let mut rows = self.ledger.0.lock();
        if let Some(at) = rows.iter().position(|row| row.0 == self.uid) {
            rows[at].1 -= self.amount;
            if rows[at].1 == 0 {
                rows.swap_remove(at);
            }
        }
    }
}
