use fnv::FnvHashMap;

use crate::frontend::router::parser::advisory_lock::{AdvisoryLock, AdvisoryLockId, LockScope};

/// Tracks advisory locks held by the current client across requests.
///
/// Resolved keys are tracked by id. The parser can't see everything the
/// server does, though: keys computed from columns or expressions, and
/// re-entrant acquisitions, which Postgres counts. Whenever a statement
/// could have left the client holding locks we can't account for, or could
/// have released the last one, the client stays pinned and the server is
/// asked before the backend is released (see `QueryEngine::verify_advisory_locks`).
#[derive(Default, Debug)]
pub(crate) struct AdvisoryLocks {
    locks: FnvHashMap<AdvisoryLockId, AdvisoryLock>,
    /// The server may hold session locks that aren't in `locks`.
    unknown: bool,
    /// Ask the server at the next idle point.
    check: bool,
}

impl AdvisoryLocks {
    pub(crate) fn merge<'a>(&mut self, locks: impl IntoIterator<Item = &'a AdvisoryLock>) {
        for lock in locks {
            if lock.unlock_all {
                self.clear();
            } else if lock.unlock {
                // Locks are re-entrant, so an unlock may or may not have released the key.
                if self.locked() {
                    if let Some(id) = lock.id {
                        self.locks.remove(&id);
                    }
                    self.check = true;
                }
            } else if lock.scope == LockScope::Session {
                match lock.id {
                    Some(id) => {
                        self.locks.entry(id).or_insert(*lock);
                    }
                    // The key comes from a column or an expression, e.g.
                    // `SELECT * FROM jobs WHERE pg_try_advisory_lock(id)`.
                    None => {
                        self.unknown = true;
                        self.check = true;
                    }
                }
            }
        }
    }

    /// The server's answer: does this connection still hold any session advisory lock?
    pub(crate) fn verified(&mut self, held: bool) {
        if !held {
            self.locks.clear();
        }
        self.unknown = held;
        self.check = false;
    }

    pub(crate) fn needs_check(&self) -> bool {
        self.check
    }

    pub(crate) fn locked(&self) -> bool {
        !self.locks.is_empty() || self.unknown || self.check
    }

    pub(crate) fn clear(&mut self) {
        self.locks.clear();
        self.unknown = false;
        self.check = false;
    }

    #[cfg(test)]
    pub(crate) fn contains(&self, id: AdvisoryLockId) -> bool {
        self.locks.contains_key(&id)
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.locks.len()
    }
}

#[cfg(test)]
mod test {
    use super::*;

    fn lock(id: Option<i64>, unlock: bool) -> AdvisoryLock {
        AdvisoryLock {
            id: id.map(AdvisoryLockId::OneParameter),
            unlock,
            unlock_all: false,
            try_lock: false,
            column_index: None,
            row_index: 0,
            scope: LockScope::Session,
        }
    }

    #[test]
    fn test_unlock_asks_server_before_unpinning() {
        let mut locks = AdvisoryLocks::default();
        locks.merge(&[lock(Some(1), false)]);
        locks.merge(&[lock(Some(1), false)]);
        locks.merge(&[lock(Some(1), true)]);
        assert!(locks.locked() && locks.needs_check());

        locks.verified(true);
        assert!(locks.locked() && !locks.needs_check());

        locks.merge(&[lock(Some(1), true)]);
        locks.verified(false);
        assert!(!locks.locked());
    }

    #[test]
    fn test_unresolved_lock_pins_and_asks_server() {
        let mut locks = AdvisoryLocks::default();
        locks.merge(&[lock(None, false)]);
        assert!(locks.locked() && locks.needs_check());

        locks.verified(false);
        assert!(!locks.locked());
    }

    #[test]
    fn test_unlock_without_locks_is_ignored() {
        let mut locks = AdvisoryLocks::default();
        locks.merge(&[lock(Some(1), true), lock(None, true)]);
        assert!(!locks.locked() && !locks.needs_check());
    }
}
