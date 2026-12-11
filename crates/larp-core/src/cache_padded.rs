//! 128-byte cache-line isolation wrapper for Zen 5 / x86-64 spatial prefetchers.
//!
//! Zen 5 L2 spatial prefetching fetches adjacent 64-byte cache-line pairs (128 B
//! buddy lines). Wrapping hot contended atomics and lock-shard elements in
//! [`CachePadded128`] prevents false sharing across both 64 B lines and 128 B
//! spatial-prefetch buddy pairs.

use core::fmt;
use core::ops::{Deref, DerefMut};

/// Pads and aligns `T` to a 128-byte boundary (two 64-byte x86-64 cache lines).
#[repr(align(128))]
#[derive(Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CachePadded128<T>(pub T);

const _: () = {
    assert!(core::mem::align_of::<CachePadded128<u8>>() == 128);
    assert!(core::mem::size_of::<CachePadded128<u8>>() == 128);
    assert!(core::mem::align_of::<CachePadded128<core::sync::atomic::AtomicU64>>() == 128);
    assert!(core::mem::size_of::<CachePadded128<core::sync::atomic::AtomicU64>>() == 128);
    assert!(core::mem::size_of::<[CachePadded128<core::sync::atomic::AtomicU64>; 16]>() == 2048);
};

impl<T> CachePadded128<T> {
    /// Wraps `val` in a 128-byte aligned cache-isolated container.
    #[inline]
    pub const fn new(val: T) -> Self {
        Self(val)
    }

    /// Unwraps the inner value.
    #[inline]
    pub fn into_inner(self) -> T {
        self.0
    }
}

impl<T> Deref for CachePadded128<T> {
    type Target = T;

    #[inline]
    fn deref(&self) -> &T {
        &self.0
    }
}

impl<T> DerefMut for CachePadded128<T> {
    #[inline]
    fn deref_mut(&mut self) -> &mut T {
        &mut self.0
    }
}

impl<T> From<T> for CachePadded128<T> {
    #[inline]
    fn from(val: T) -> Self {
        Self(val)
    }
}

impl<T: fmt::Debug> fmt::Debug for CachePadded128<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

#[cfg(test)]
mod tests {
    use super::CachePadded128;
    use std::sync::atomic::{AtomicU64, Ordering};

    #[test]
    fn size_and_alignment_isolate_128b_buddy_pairs() {
        let arr: [CachePadded128<AtomicU64>; 16] =
            std::array::from_fn(|i| CachePadded128::new(AtomicU64::new(i as u64)));
        assert_eq!(std::mem::align_of_val(&arr[0]), 128);
        assert_eq!(std::mem::size_of_val(&arr[0]), 128);
        for i in 0..15 {
            let a = (&raw const arr[i]) as usize;
            let b = (&raw const arr[i + 1]) as usize;
            assert_eq!(a % 128, 0);
            assert_eq!(b - a, 128);
        }
        arr[3].fetch_add(10, Ordering::Relaxed);
        assert_eq!(arr[3].load(Ordering::Relaxed), 13);
    }
}
