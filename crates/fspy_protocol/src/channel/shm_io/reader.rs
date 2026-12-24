//! The reader side: seal the channel, then iterate the committed frames.
//!
//! Neither step walks the table or waits for a writer, and no payload byte
//! is copied. The reader keeps the mapping alive and hands out each
//! committed span on demand. Those borrows hold because nothing writes to
//! a committed span again (committing uses up the writer's frame) and it
//! never overlaps what a live writer may touch.
//!
//! A span's offset and length come from the writer that reserved them, and
//! nothing here re-checks them. That rests on the promise made at attach:
//! only this protocol touches the region. A process that scribbles on it
//! some other way breaks the promise, and this code does not defend
//! against that.

use std::{
    fmt,
    iter::FusedIterator,
    ops::Deref,
    ptr::NonNull,
    slice,
    sync::atomic::{AtomicU64, Ordering},
};

use super::{
    AsRawSlice,
    layout::{
        AbortSlotState, GATE_ABORTED, GATE_OVERFLOW, GATE_SEALED, MappedLayout, SlotState, to_usize,
    },
};

/// Opaque abort payload committed by the first writer that aborted the channel.
///
/// Owns the mapping `M` so the committed bytes can be read in place without
/// copying; dropping it releases the mapping.
pub struct AbortFrame<M> {
    ptr: NonNull<u8>,
    len: usize,
    /// Owns the region `ptr` points into. Declared last so fields drop in order.
    _mem: M,
}

// SAFETY: `ptr` points into the independently owned mapping `_mem` at an
// immutable committed abort span (or is dangling with `len == 0`), so moving
// or sharing `AbortFrame` across threads is sound whenever `M` is.
unsafe impl<M: Send> Send for AbortFrame<M> {}
// SAFETY: see the `Send` impl.
unsafe impl<M: Sync> Sync for AbortFrame<M> {}

impl<M> AbortFrame<M> {
    /// Returns the committed abort payload bytes.
    #[must_use]
    pub const fn as_bytes(&self) -> &[u8] {
        // SAFETY: either `len == 0` with a dangling aligned `NonNull`, or
        // `(ptr, len)` is the immutable committed span inside `_mem`, which
        // stays alive for `&self`.
        unsafe { slice::from_raw_parts(self.ptr.as_ptr().cast_const(), self.len) }
    }
}

impl<M> Deref for AbortFrame<M> {
    type Target = [u8];

    fn deref(&self) -> &Self::Target {
        self.as_bytes()
    }
}

impl<M> AsRef<[u8]> for AbortFrame<M> {
    fn as_ref(&self) -> &[u8] {
        self.as_bytes()
    }
}

impl<M> fmt::Debug for AbortFrame<M> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AbortFrame").field("len", &self.len).finish_non_exhaustive()
    }
}

/// Why a channel could not be sealed.
#[derive(thiserror::Error)]
pub enum SealError<M> {
    /// The mapping cannot hold the protocol at all (see
    /// [`MappedLayout::new`]).
    #[error("the shared-memory region cannot host the channel")]
    UnsupportedRegion,
    /// `ShmReader::seal` was already called on this channel; a second seal
    /// cannot account for claims refused since the first.
    #[error("the shared-memory channel was already sealed")]
    AlreadySealed,
    /// A writer's claim exceeded the region's slot table, payload space, or
    /// 32-bit descriptor length limit.
    #[error("the shared-memory channel ran out of capacity")]
    Capacity,
    /// A writer explicitly aborted the channel via
    /// [`AbortFrameMut::finish`](super::writer::AbortFrameMut::finish),
    /// carrying the committed opaque payload bytes.
    #[error("a writer aborted the shared-memory channel")]
    Aborted(AbortFrame<M>),
}

impl<M> fmt::Debug for SealError<M> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedRegion => f.write_str("UnsupportedRegion"),
            Self::AlreadySealed => f.write_str("AlreadySealed"),
            Self::Capacity => f.write_str("Capacity"),
            Self::Aborted(frame) => f.debug_tuple("Aborted").field(frame).finish(),
        }
    }
}

/// A reader over the committed frames of a sealed channel, serving them
/// straight out of the mapping. It holds no buffer of its own, so sealing
/// allocates nothing; dropping it releases the mapping.
pub struct ShmReader<M> {
    /// Where the payload area is, for turning descriptors into spans.
    payload_start: NonNull<u8>,
    /// The slots the seal admitted, in claim order.
    table: NonNull<[AtomicU64]>,
    /// Owns the region the pointers point into. Declared after them:
    /// fields drop in order, and the borrower must go first.
    _mem: M,
}

// SAFETY: the reader only loads counters and descriptors atomically, and
// reads committed spans that nothing writes to any more; the stored
// pointers point into the mapped memory, which is owned separately and
// does not move, not into the reader itself.
unsafe impl<M: Send> Send for ShmReader<M> {}
// SAFETY: see the `Send` impl.
unsafe impl<M: Sync> Sync for ShmReader<M> {}

impl<M: AsRawSlice> ShmReader<M> {
    /// Seals the channel against further records and returns the reader of
    /// its committed frames.
    ///
    /// A reader exists only for a channel that kept everything. If a claim
    /// had already failed, or someone sealed earlier, there is no complete
    /// set of records and this fails instead.
    ///
    /// One atomic operation fixes how far iteration goes and shuts the
    /// gate, so it neither waits for a writer nor walks the table. A claim
    /// taken before that point but committed after it shows up if the
    /// store lands before the read reaches its slot; one taken after it
    /// lands in a slot iteration never reaches.
    ///
    /// # Safety
    ///
    /// Same contract as [`ShmWriter::new`](super::ShmWriter::new):
    ///
    /// - `mem.as_raw_slice()` must return a stable, valid pointer to the
    ///   whole region for the reader's lifetime.
    /// - The region must have been zero-initialized when it was created and
    ///   accessed only through this protocol since.
    /// - `slots` must be the count the region was created with.
    ///
    /// # Errors
    ///
    /// [`SealError`]: the mapping cannot hold the protocol, or the channel
    /// was already closed before this call. When multiple close gates are set,
    /// they are reported in precedence order: [`SealError::AlreadySealed`],
    /// then [`SealError::Aborted`], then [`SealError::Capacity`].
    pub unsafe fn seal(mem: M, slots: usize) -> Result<Self, SealError<M>> {
        // SAFETY: forwarded from this function's contract, which keeps the
        // region valid for as long as the reader lives, and so for every
        // use of the pointers, which are stored in the reader and dropped
        // with it.
        let Some(mapped) = (unsafe { MappedLayout::new(mem.as_raw_slice(), slots) }) else {
            return Err(SealError::UnsupportedRegion);
        };

        // Draw the boundary and shut the seal gate in one step (rules 1 & 4):
        // `Acquire` synchronizes-with `AbortFrameMut::finish`'s `Release` so
        // seeing `GATE_ABORTED` guarantees `abort_slot` and its payload bytes
        // are visible.
        let prev = mapped.claims().fetch_or(GATE_SEALED, Ordering::Acquire);
        if prev & GATE_SEALED != 0 {
            return Err(SealError::AlreadySealed);
        }
        if prev & GATE_ABORTED != 0 {
            let slot_value = mapped.abort_slot().load(Ordering::Acquire);
            let frame = match AbortSlotState::decode(slot_value) {
                AbortSlotState::CommittedEmpty => {
                    AbortFrame { ptr: NonNull::dangling(), len: 0, _mem: mem }
                }
                AbortSlotState::Committed { offset, len } => AbortFrame {
                    // SAFETY: the committed abort descriptor names the span
                    // its writer reserved inside the payload area, and nothing
                    // mutates a committed abort span again.
                    ptr: unsafe { mapped.payload_start.add(to_usize(offset)) },
                    len: to_usize(len.get()),
                    _mem: mem,
                },
                AbortSlotState::Empty => {
                    unreachable!("GATE_ABORTED is only set after abort_slot is committed")
                }
            };
            return Err(SealError::Aborted(frame));
        }
        if prev & GATE_OVERFLOW != 0 {
            return Err(SealError::Capacity);
        }
        // All three gate bits were clear in `prev`, so `prev` is the pure
        // claim count.
        //
        // The count runs past the table whenever writers attempt more
        // claims than there are slots: one bumps the counter, finds its
        // index out of range, and only then sets `GATE_OVERFLOW`, so a seal
        // landing in that window reads the higher count with the gate
        // still clear. Such a count names slots that do not exist, so the
        // fall-back reads the whole table.
        //
        // Not an error, either: that writer performs the operation it
        // failed to record only after this boundary, and if it died first
        // it never performed one at all.
        let slots = mapped.table();
        let admitted = slots.get(..to_usize(prev)).unwrap_or(slots);

        // The admitted slots, kept as a raw pointer so the reader needs
        // no lifetime.
        // SAFETY of every later read through it: it points into the
        // mapping this reader owns, and a slot is an `AtomicU64`, so a
        // writer storing a descriptor never invalidates it.
        let table = NonNull::from_ref(admitted);
        Ok(Self { payload_start: mapped.payload_start, table, _mem: mem })
    }

    /// Iterates over the committed frames in claim order.
    ///
    /// Reads the descriptor table as it goes, so a writer that was still
    /// filling a frame when the channel was sealed may appear in a later
    /// call and not an earlier one. Everything it yields is a whole frame
    /// whose writer finished it.
    pub const fn iter(&self) -> Iter<'_> {
        Iter {
            payload_start: self.payload_start,
            // SAFETY: the slots live in the mapping this reader owns, and
            // each one is an `AtomicU64`, so writers storing descriptors
            // through their own pointers never invalidate this borrow. It
            // lasts no longer than `&self`, and so no longer than the
            // mapping.
            table: unsafe { self.table.as_ref() },
        }
    }
}

impl<M> fmt::Debug for ShmReader<M> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ShmReader").field("slots", &self.table.len()).finish_non_exhaustive()
    }
}

/// Iterator over a [`ShmReader`]'s committed frames, in claim order.
pub struct Iter<'a> {
    /// Where the payload area is, for turning descriptors into spans.
    payload_start: NonNull<u8>,
    /// The admitted slots this iterator has not reached yet.
    table: &'a [AtomicU64],
}

impl<'a> Iterator for Iter<'a> {
    type Item = &'a [u8];

    fn next(&mut self) -> Option<Self::Item> {
        while let Some((slot, rest)) = self.table.split_first() {
            self.table = rest;
            // Rule 3: `Acquire`, so a descriptor this load sees brings
            // its payload bytes with it.
            let slot_value = slot.load(Ordering::Acquire);
            // An unfinished slot published nothing.
            let SlotState::Committed { offset, len } = SlotState::decode(slot_value) else {
                continue;
            };
            // SAFETY: a committed descriptor names the span its writer
            // reserved inside the payload area, and the attach contract
            // says nothing but this protocol writes the region, so these
            // are the bits a writer put here. Nothing writes to a
            // committed span any more, and the reader borrowed for `'a`
            // keeps the mapping alive.
            return Some(unsafe {
                slice::from_raw_parts(
                    self.payload_start.add(to_usize(offset)).as_ptr().cast_const(),
                    to_usize(len.get()),
                )
            });
        }
        None
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        // One frame per remaining slot at most; how many are committed is
        // only known by reading them.
        (0, Some(self.table.len()))
    }
}

impl FusedIterator for Iter<'_> {}

impl<'a, M: AsRawSlice> IntoIterator for &'a ShmReader<M> {
    type IntoIter = Iter<'a>;
    type Item = &'a [u8];

    fn into_iter(self) -> Iter<'a> {
        self.iter()
    }
}
