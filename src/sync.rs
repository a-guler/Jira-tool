//! Locks that go on working after a crash.
use std::sync::{Mutex, MutexGuard};

/// `m.locked()`: the lock, also when a thread crashed while it held it. The app keeps running
/// after a crash in one job, so what the job shared must stay usable; everything behind these
/// locks is written in one step (the database rolls an open transaction back).
pub trait Locked<T> {
    fn locked(&self) -> MutexGuard<'_, T>;
}

impl<T> Locked<T> for Mutex<T> {
    fn locked(&self) -> MutexGuard<'_, T> {
        self.lock().unwrap_or_else(|p| p.into_inner())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_crash_does_not_block_the_lock() {
        let m = Mutex::new(1);
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut g = m.lock().unwrap();
            *g = 2;
            panic!("crash while holding the lock");
        }));
        assert!(m.lock().is_err());
        assert_eq!(*m.locked(), 2);
    }
}
