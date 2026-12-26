use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

static NEXT_HANDLE: AtomicU64 = AtomicU64::new(1);

type Slot<T> = Arc<Mutex<Option<T>>>;

pub struct Registry<T> {
    slots: Mutex<BTreeMap<u64, Slot<T>>>,
}

impl<T> Registry<T> {
    pub const fn new() -> Self {
        Self {
            slots: Mutex::new(BTreeMap::new()),
        }
    }

    fn slots(&self) -> MutexGuard<'_, BTreeMap<u64, Slot<T>>> {
        self.slots.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn insert(&self, value: T) -> u64 {
        let handle = NEXT_HANDLE.fetch_add(1, Ordering::Relaxed);
        self.slots()
            .insert(handle, Arc::new(Mutex::new(Some(value))));
        handle
    }

    pub fn with<R>(&self, handle: u64, action: impl FnOnce(&mut T) -> R) -> Option<R> {
        let slot = Arc::clone(self.slots().get(&handle)?);
        let mut held = slot.lock().ok()?;
        held.as_mut().map(action)
    }

    pub fn remove(&self, handle: u64) -> Option<T> {
        let slot = self.slots().remove(&handle)?;
        let mut held = slot.lock().unwrap_or_else(PoisonError::into_inner);
        held.take()
    }
}

#[cfg(test)]
mod tests {
    use std::panic::{AssertUnwindSafe, catch_unwind};

    use super::Registry;

    #[test]
    fn handles_are_unique_across_registries_and_never_reused() {
        let numbers = Registry::new();
        let texts = Registry::new();
        let first = numbers.insert(1u8);
        let second = texts.insert("two");
        assert!(first != 0 && second != 0 && first != second);
        assert_eq!(texts.with(first, |text| text.len()), None);
        assert_eq!(numbers.remove(first), Some(1));
        assert_eq!(numbers.remove(first), None);
        assert_ne!(numbers.insert(3), first);
    }

    #[test]
    fn a_value_that_panicked_is_only_removable() {
        let numbers = Registry::new();
        let handle = numbers.insert(7u8);
        let stopped = catch_unwind(AssertUnwindSafe(|| {
            numbers.with(handle, |_| panic!("synthetic failure"))
        }));
        assert!(stopped.is_err());
        assert_eq!(numbers.with(handle, |value| *value), None);
        assert_eq!(numbers.remove(handle), Some(7));
    }
}
