//! Refcounted byte buffers: [`Bytes`] shared and immutable, [`BytesMut`]
//! owned and growable.
//!
//! These are the two types the whole crate is built on, so they are ours. The
//! properties that matter are the ones `MediaBuffer` advertises, and each is a
//! consequence of the layout rather than a promise:
//!
//! - **Cloning a [`Bytes`] is free.** It bumps a refcount and copies two
//!   integers; the payload is never touched.
//! - **Slicing a [`Bytes`] allocates nothing.** A slice is the same `Arc` with
//!   a narrower range, so a sub-frame costs the same as a frame.
//! - **[`BytesMut::freeze`] does not copy.** The `Vec` is moved into an `Arc`;
//!   the data pointer it owns never changes address.
//!
//! The payload address is stable for as long as any handle to it lives, which
//! is what lets a binding hand the bytes to another runtime without copying
//! them and keep them alive with a clone.
//!
//! All of it is safe code — no raw pointers, no `unsafe`. A foreign allocation
//! cannot be adopted without copying it in once, and that is deliberate: the
//! measured cost of the copy is far below the cost of the lifetime bugs the
//! alternative invites, and a pool removes the allocation that actually hurts.

use std::fmt;
use std::ops::{Deref, DerefMut, Range};
use std::sync::Arc;

// ─── Bytes ───────────────────────────────────────────────────────────────────

/// An immutable, refcounted view over a byte buffer.
///
/// Clones share one allocation. The view may be narrower than the allocation
/// it points into, which is how [`Bytes::slice`] avoids copying.
#[derive(Clone, Default)]
pub struct Bytes {
    buf: Arc<Vec<u8>>,
    start: usize,
    end: usize,
}

impl Bytes {
    /// An empty `Bytes`.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Take ownership of a `Vec` without copying its contents.
    #[must_use]
    pub fn from_vec(data: Vec<u8>) -> Self {
        let end = data.len();
        Self {
            buf: Arc::new(data),
            start: 0,
            end,
        }
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.end - self.start
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.end == self.start
    }

    /// A narrower view over the same allocation. Nothing is copied.
    ///
    /// # Panics
    /// If the range is outside this view. Callers that cannot guarantee the
    /// range should use [`Bytes::try_slice`].
    #[must_use]
    pub fn slice(&self, range: Range<usize>) -> Self {
        self.try_slice(range)
            .expect("slice range out of bounds for this Bytes")
    }

    /// A narrower view over the same allocation, or `None` if the range does
    /// not fit. Nothing is copied.
    #[must_use]
    pub fn try_slice(&self, range: Range<usize>) -> Option<Self> {
        if range.start > range.end || range.end > self.len() {
            return None;
        }
        Some(Self {
            buf: Arc::clone(&self.buf),
            start: self.start + range.start,
            end: self.start + range.end,
        })
    }

    /// Take the allocation back for reuse, if nobody else holds it and this
    /// view covers the whole thing. Returns the handle unchanged otherwise.
    ///
    /// This is what lets a pool reclaim a frame's memory instead of handing it
    /// to the allocator, which on a large frame hands it to the kernel.
    ///
    /// # Errors
    /// Returns `Err(self)` when another handle is live or the view is partial.
    pub fn try_into_vec(self) -> std::result::Result<Vec<u8>, Self> {
        if self.start != 0 || self.end != self.buf.len() {
            return Err(self);
        }
        let Self { buf, start, end } = self;
        Arc::try_unwrap(buf).map_err(|buf| Self { buf, start, end })
    }

    /// Number of live handles to the underlying allocation, this one included.
    ///
    /// Exposed because a binding handing the payload to another runtime needs
    /// to know the allocation is still shared, and because a pool can only
    /// reclaim an allocation nobody else holds.
    #[must_use]
    pub fn ref_count(&self) -> usize {
        Arc::strong_count(&self.buf)
    }
}

impl Deref for Bytes {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        &self.buf[self.start..self.end]
    }
}

impl AsRef<[u8]> for Bytes {
    fn as_ref(&self) -> &[u8] {
        self
    }
}

impl From<Vec<u8>> for Bytes {
    fn from(data: Vec<u8>) -> Self {
        Self::from_vec(data)
    }
}

impl From<&[u8]> for Bytes {
    fn from(data: &[u8]) -> Self {
        Self::from_vec(data.to_vec())
    }
}

impl PartialEq for Bytes {
    fn eq(&self, other: &Self) -> bool {
        self[..] == other[..]
    }
}

impl Eq for Bytes {}

impl PartialEq<[u8]> for Bytes {
    fn eq(&self, other: &[u8]) -> bool {
        self[..] == *other
    }
}

impl fmt::Debug for Bytes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Bytes({} bytes)", self.len())
    }
}

// ─── BytesMut ────────────────────────────────────────────────────────────────

/// An owned, growable byte buffer that can be frozen into [`Bytes`] without
/// copying.
#[derive(Default)]
pub struct BytesMut {
    buf: Vec<u8>,
}

impl BytesMut {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            buf: Vec::with_capacity(capacity),
        }
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.buf.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.buf.is_empty()
    }

    #[must_use]
    pub fn capacity(&self) -> usize {
        self.buf.capacity()
    }

    /// Drop the contents, keep the allocation. This is the operation a pool
    /// exists for: the next frame writes into memory that is already resident,
    /// instead of memory the kernel has to hand over and zero again.
    pub fn clear(&mut self) {
        self.buf.clear();
    }

    pub fn truncate(&mut self, len: usize) {
        self.buf.truncate(len);
    }

    pub fn reserve(&mut self, additional: usize) {
        self.buf.reserve(additional);
    }

    pub fn extend_from_slice(&mut self, data: &[u8]) {
        self.buf.extend_from_slice(data);
    }

    pub fn resize(&mut self, len: usize, value: u8) {
        self.buf.resize(len, value);
    }

    /// Share the buffer immutably. The allocation is moved, not copied, so the
    /// payload keeps its address.
    #[must_use]
    pub fn freeze(self) -> Bytes {
        Bytes::from_vec(self.buf)
    }

    #[must_use]
    pub fn into_vec(self) -> Vec<u8> {
        self.buf
    }
}

impl Deref for BytesMut {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        &self.buf
    }
}

impl DerefMut for BytesMut {
    fn deref_mut(&mut self) -> &mut [u8] {
        &mut self.buf
    }
}

impl AsRef<[u8]> for BytesMut {
    fn as_ref(&self) -> &[u8] {
        &self.buf
    }
}

impl AsMut<[u8]> for BytesMut {
    fn as_mut(&mut self) -> &mut [u8] {
        &mut self.buf
    }
}

impl Extend<u8> for BytesMut {
    fn extend<I: IntoIterator<Item = u8>>(&mut self, iter: I) {
        self.buf.extend(iter);
    }
}

impl<'a> Extend<&'a u8> for BytesMut {
    fn extend<I: IntoIterator<Item = &'a u8>>(&mut self, iter: I) {
        self.buf.extend(iter.into_iter().copied());
    }
}

impl From<Vec<u8>> for BytesMut {
    fn from(buf: Vec<u8>) -> Self {
        Self { buf }
    }
}

impl fmt::Debug for BytesMut {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "BytesMut({}/{} bytes)", self.len(), self.capacity())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cloning_shares_one_allocation() {
        let a = Bytes::from_vec(vec![1, 2, 3, 4]);
        let b = a.clone();
        assert_eq!(a.ref_count(), 2);
        assert_eq!(a.as_ptr(), b.as_ptr(), "a clone must not copy the payload");
        drop(b);
        assert_eq!(a.ref_count(), 1);
    }

    #[test]
    fn slicing_does_not_copy() {
        let a = Bytes::from_vec((0u8..=255).collect());
        let mid = a.slice(64..192);
        assert_eq!(mid.len(), 128);
        assert_eq!(mid[0], 64);
        assert_eq!(mid[127], 191);
        // The slice points into the original allocation, 64 bytes along.
        assert_eq!(distance(&a, &mid), 64);
        // ...and can be sliced again, relative to itself.
        let inner = mid.slice(8..16);
        assert_eq!(inner[0], 72);
        assert_eq!(distance(&a, &inner), 72);
    }

    /// Distance in bytes between two views into the same allocation, read as
    /// addresses so neither pointer is dereferenced.
    fn distance(whole: &Bytes, part: &Bytes) -> usize {
        part.as_ptr() as usize - whole.as_ptr() as usize
    }

    #[test]
    fn out_of_range_slices_are_refused() {
        let a = Bytes::from_vec(vec![0; 10]);
        assert!(a.try_slice(0..10).is_some());
        assert!(a.try_slice(10..10).is_some());
        assert!(a.try_slice(0..11).is_none());
        // A backwards range is refused rather than silently read as empty.
        #[allow(clippy::reversed_empty_ranges)]
        let backwards = a.try_slice(6..5);
        assert!(backwards.is_none());
        let mid = a.slice(2..8);
        // A sub-slice is bounded by its own view, not by the allocation.
        assert!(mid.try_slice(0..6).is_some());
        assert!(mid.try_slice(0..7).is_none());
    }

    #[test]
    fn freezing_keeps_the_address() {
        let mut m = BytesMut::with_capacity(1024);
        m.extend_from_slice(&[7u8; 512]);
        let before = m.as_ptr();
        let frozen = m.freeze();
        assert_eq!(frozen.len(), 512);
        assert_eq!(frozen.as_ptr(), before, "freeze must not copy");
    }

    #[test]
    fn clearing_keeps_the_allocation() {
        let mut m = BytesMut::with_capacity(4096);
        m.extend_from_slice(&[1u8; 4096]);
        let before = m.as_ptr();
        m.clear();
        assert_eq!(m.len(), 0);
        assert_eq!(m.capacity(), 4096);
        m.extend_from_slice(&[2u8; 4096]);
        assert_eq!(m.as_ptr(), before, "reuse must not reallocate");
    }

    #[test]
    fn the_allocation_can_be_taken_back_when_unshared() {
        let a = Bytes::from_vec(vec![3u8; 128]);
        let ptr = a.as_ptr();
        let v = a.try_into_vec().expect("sole handle");
        assert_eq!(v.as_ptr(), ptr, "reclaim must not copy");
        assert_eq!(v.len(), 128);
    }

    #[test]
    fn a_shared_or_partial_view_is_not_reclaimed() {
        let a = Bytes::from_vec(vec![3u8; 128]);
        let b = a.clone();
        let a = a.try_into_vec().expect_err("another handle is live");
        drop(b);
        // Partial views keep the allocation too: the rest is not theirs to give.
        let part = a.slice(0..64);
        assert!(part.try_into_vec().is_err());
        assert!(a.try_into_vec().is_ok());
    }

    #[test]
    fn empty_and_equality() {
        assert!(Bytes::new().is_empty());
        assert_eq!(Bytes::from_vec(vec![1, 2]), Bytes::from(&[1u8, 2][..]));
        assert_ne!(Bytes::from_vec(vec![1, 2]), Bytes::from_vec(vec![1, 3]));
        // Equality is by content, not by allocation.
        let a = Bytes::from_vec(vec![9; 32]);
        assert_eq!(a, a.clone());
        assert_eq!(a.slice(0..4), Bytes::from_vec(vec![9; 4]));
    }
}
