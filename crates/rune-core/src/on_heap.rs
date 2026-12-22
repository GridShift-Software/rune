//! Thread-local values that live on the heap.
//!
//! Windows copies a program's whole thread-local block into every thread of the process, the
//! system's own pool, loader and COM threads included. A large value kept in the block costs its
//! size once per thread, used there or not. [`OnHeap`] leaves one pointer in the block, and
//! [`HeapCell`] is a `RefCell` that does.

use std::cell::{BorrowError, BorrowMutError, Ref, RefCell, RefMut};
use std::thread::LocalKey;

/// A `RefCell` whose value is made on the heap when it is first borrowed.
pub struct HeapCell<T> {
    slot: RefCell<Option<Box<T>>>,
    make: fn() -> T,
}

impl<T> HeapCell<T> {
    pub const fn new(make: fn() -> T) -> Self {
        Self { slot: RefCell::new(None), make }
    }

    fn made<'a>(&self, slot: RefMut<'a, Option<Box<T>>>) -> RefMut<'a, T> {
        RefMut::map(slot, |slot| &mut **slot.get_or_insert_with(|| Box::new((self.make)())))
    }

    #[inline]
    pub fn borrow_mut(&self) -> RefMut<'_, T> {
        self.made(self.slot.borrow_mut())
    }

    #[inline]
    pub fn try_borrow_mut(&self) -> Result<RefMut<'_, T>, BorrowMutError> {
        Ok(self.made(self.slot.try_borrow_mut()?))
    }

    #[inline]
    pub fn borrow(&self) -> Ref<'_, T> {
        self.try_borrow().expect("already mutably borrowed")
    }

    #[inline]
    pub fn try_borrow(&self) -> Result<Ref<'_, T>, BorrowError> {
        if self.slot.try_borrow()?.is_none() {
            drop(self.borrow_mut());
        }
        Ok(Ref::map(self.slot.try_borrow()?, |slot| slot.as_deref().expect("made above")))
    }
}

/// What a `LocalKey` offers for a `RefCell`, for a [`HeapCell`].
pub trait HeapKey<T> {
    fn with_borrow<R>(&'static self, f: impl FnOnce(&T) -> R) -> R;
    fn with_borrow_mut<R>(&'static self, f: impl FnOnce(&mut T) -> R) -> R;
}

impl<T: 'static> HeapKey<T> for LocalKey<HeapCell<T>> {
    #[inline]
    fn with_borrow<R>(&'static self, f: impl FnOnce(&T) -> R) -> R {
        self.with(|cell| f(&cell.borrow()))
    }

    #[inline]
    fn with_borrow_mut<R>(&'static self, f: impl FnOnce(&mut T) -> R) -> R {
        self.with(|cell| f(&mut cell.borrow_mut()))
    }
}

/// A value made on the heap when it is first asked for.
pub struct OnHeap<T>(Option<Box<T>>);

impl<T> OnHeap<T> {
    pub const fn new() -> Self {
        Self(None)
    }

    /// The value, or `None` while nothing has asked for it.
    #[inline]
    pub fn made(&self) -> Option<&T> {
        self.0.as_deref()
    }

    /// [`made`](Self::made), to change.
    #[inline]
    pub fn made_mut(&mut self) -> Option<&mut T> {
        self.0.as_deref_mut()
    }

    /// Frees the value. The next [`get`](Self::get) makes a new one.
    #[inline]
    pub fn free(&mut self) {
        self.0 = None;
    }
}

impl<T: Default> OnHeap<T> {
    /// The value, made now if this is the first use.
    #[inline]
    pub fn get(&mut self) -> &mut T {
        self.0.get_or_insert_with(Box::default)
    }
}

impl<T> Default for OnHeap<T> {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::{HeapCell, HeapKey, OnHeap};

    #[test]
    fn a_heap_cell_borrows_as_a_ref_cell_does() {
        thread_local! {
            static SLOT: HeapCell<[u64; 32]> = const { HeapCell::new(|| [7; 32]) };
        }
        assert_eq!(std::mem::size_of::<HeapCell<[u64; 32]>>(), 3 * std::mem::size_of::<usize>());
        assert_eq!(SLOT.with_borrow(|v| v[31]), 7, "made by the first borrow, whichever it is");
        SLOT.with_borrow_mut(|v| v[0] = 9);
        SLOT.with(|cell| {
            let held = cell.borrow();
            assert_eq!((held[0], cell.borrow()[1]), (9, 7));
            assert!(cell.try_borrow_mut().is_err());
            drop(held);
            let held = cell.borrow_mut();
            assert!(cell.try_borrow().is_err());
            drop(held);
            assert_eq!(cell.try_borrow_mut().map(|v| v[0]).ok(), Some(9));
        });
        std::thread::spawn(|| assert_eq!(SLOT.with_borrow(|v| v[0]), 7)).join().expect("a thread has its own");
    }

    #[test]
    fn a_value_is_made_on_first_use_and_again_after_it_was_freed() {
        let mut slot: OnHeap<[u64; 32]> = OnHeap::new();
        assert_eq!(std::mem::size_of_val(&slot), std::mem::size_of::<usize>());
        assert!(slot.made().is_none() && slot.made_mut().is_none());
        slot.get()[3] = 7;
        assert_eq!(slot.made().map(|v| v[3]), Some(7));
        slot.free();
        assert!(slot.made().is_none());
        assert_eq!(slot.get()[3], 0);
    }
}
