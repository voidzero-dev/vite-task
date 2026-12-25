//! The writer side: claim a frame, fill it, finish it.

use core::{
    num::{NonZeroU32, NonZeroUsize},
    ops::{Deref, DerefMut},
    slice,
    sync::atomic::{AtomicU64, Ordering},
};

use super::{
    AsRawSlice,
    layout::{
        ANY_CLOSED, AbortSlotState, GATE_ABORTED, GATE_OVERFLOW, MappedLayout, SlotState, to_usize,
    },
};

/// A shared-memory frame writer, usable from many threads and processes at
/// once. Each frame is reserved atomically, filled in a span no one else
/// can touch, and published with one atomic write (the ordering contract
/// in [`super::layout`]).
pub struct ShmWriter<M> {
    mapped: MappedLayout,
    /// Owns the region the pointers point into. Declared after them:
    /// fields drop in order, and the borrower must go first.
    _mem: M,
}

// SAFETY: the writer touches the region only through the protocol's
// atomics, which synchronize access from any thread; the stored pointers
// point into the mapped memory, which is owned separately and does not
// move, not into the writer itself.
unsafe impl<M: Send> Send for ShmWriter<M> {}
// SAFETY: see the `Send` impl; the writer's shared-reference API is
// internally synchronized by the protocol.
unsafe impl<M: Sync> Sync for ShmWriter<M> {}

/// Why a frame could not be claimed.
#[derive(thiserror::Error, Clone, Copy, PartialEq, Eq, Debug)]
pub enum ClaimError {
    /// A close gate is set, by a seal, by an earlier failed claim, or by
    /// [`AbortFrameMut::finish`]. Dropping the record is right in every
    /// case: the receiver had stopped collecting, or that same gate already
    /// fails its seal.
    #[error("the channel has been closed")]
    Closed,
    /// No room left, or a frame longer than the `u32::MAX` a descriptor
    /// can describe. This claim set `GATE_OVERFLOW` on its way out, so the
    /// seal will fail and every later claim is refused.
    #[error("no space left in the shared-memory region")]
    Capacity,
}

impl<M: AsRawSlice> ShmWriter<M> {
    /// Creates a writer on a shared-memory region whose table holds
    /// `slots` descriptors, or `None` when the region cannot hold the
    /// protocol (see [`MappedLayout::new`]), as a truncated or unrelated
    /// file cannot.
    ///
    /// # Safety
    ///
    /// - `mem.as_raw_slice()` must return a stable, valid pointer to the
    ///   whole region for the writer's lifetime.
    /// - The region must have been zero-initialized when it was created and
    ///   accessed only through this protocol since.
    /// - `slots` must be the count the region was created with.
    pub unsafe fn new(mem: M, slots: usize) -> Option<Self> {
        // SAFETY: forwarded from this function's contract, which keeps the
        // region valid, and used only by this protocol, for as long as the
        // writer lives, and so for every use of the pointers, which are
        // stored in the writer and dropped with it.
        let mapped = unsafe { MappedLayout::new(mem.as_raw_slice(), slots) }?;
        Some(Self { mapped, _mem: mem })
    }

    /// Whether any close gate is set, by a seal, by a failed claim, or by
    /// [`AbortFrameMut::finish`].
    pub fn is_closed(&self) -> bool {
        self.mapped.claims().load(Ordering::Relaxed) & ANY_CLOSED != 0
    }

    /// Claims an opaque abort payload of `payload_size` bytes to abort the
    /// channel (rule 4).
    ///
    /// Unlike [`Self::claim_frame`], `payload_size` may be zero (which needs no
    /// payload bytes and cannot fail on capacity). The channel stays open until
    /// [`AbortFrameMut::finish`] runs; dropping the returned handle abandons
    /// the abort cleanly, as if the writer died before performing the
    /// unrecorded action.
    ///
    /// If the payload area has no room for `payload_size` bytes (or it exceeds
    /// `u32::MAX`), this sets `GATE_OVERFLOW` and returns
    /// [`ClaimError::Capacity`] so the receiver still knows records were lost.
    pub fn claim_abort(&self, payload_size: usize) -> Result<AbortFrameMut<'_>, ClaimError> {
        let mapped = self.mapped;
        if self.is_closed() {
            return Err(ClaimError::Closed);
        }

        let Some(payload_size) = NonZeroUsize::new(payload_size) else {
            return Ok(AbortFrameMut {
                claims: self.mapped.claims(),
                abort_slot: self.mapped.abort_slot(),
                slot_to_commit: AbortSlotState::CommittedEmpty.encode(),
                content: &mut [],
            });
        };

        let mark_overflow = || {
            self.mark_overflow();
            ClaimError::Capacity
        };

        let Ok(payload_size) = NonZeroU32::try_from(payload_size) else {
            return Err(mark_overflow());
        };
        let reservation = u64::from(payload_size.get());
        let payload_start = mapped.payload_reserved().fetch_add(reservation, Ordering::Relaxed);
        let Some(payload_offset) =
            fitted_offset(payload_start, payload_size.get(), mapped.payload_len)
        else {
            return Err(mark_overflow());
        };

        // SAFETY: the reservation owns this span exclusively inside the payload
        // area; nothing reads it until `AbortFrameMut::finish` publishes its
        // descriptor into `abort_slot` and sets `GATE_ABORTED`.
        let content = unsafe {
            slice::from_raw_parts_mut(
                mapped.payload_start.add(to_usize(payload_offset)).as_ptr(),
                to_usize(payload_size.get()),
            )
        };
        Ok(AbortFrameMut {
            claims: self.mapped.claims(),
            abort_slot: self.mapped.abort_slot(),
            slot_to_commit: AbortSlotState::Committed { offset: payload_offset, len: payload_size }
                .encode(),
            content,
        })
    }

    #[cfg(test)]
    pub fn try_abort(&self, payload: &[u8]) -> bool {
        let Ok(mut frame) = self.claim_abort(payload.len()) else {
            return false;
        };
        frame.copy_from_slice(payload);
        frame.finish();
        true
    }

    /// Marks the channel overflowed, shutting it against further claims.
    fn mark_overflow(&self) {
        self.mapped.claims().fetch_or(GATE_OVERFLOW, Ordering::Relaxed);
    }

    /// Claims a frame of exactly `frame_size` bytes. Wait-free: two
    /// `fetch_add`s, no retry loop (rule 1).
    ///
    /// The receiver cannot see the frame until [`FrameMut::finish`]
    /// commits it. Dropping it gives the claim up, and the receiver
    /// ignores the slot as if the writer had died. A claim that does not
    /// fit returns [`ClaimError::Capacity`], after setting `GATE_OVERFLOW`.
    pub fn claim_frame(&self, frame_size: NonZeroUsize) -> Result<FrameMut<'_>, ClaimError> {
        let mapped = self.mapped;

        // Best-effort fast path: bail before reserving payload bytes when a
        // gate is already shut, avoiding unnecessary atomic RMWs and spurious
        // `Capacity` errors for late writers.
        if self.is_closed() {
            return Err(ClaimError::Closed);
        }

        // Capacity overflow (rule 1): the overflow gate marks the frames
        // incomplete and shuts the channel down for later claims.
        let mark_overflow = || {
            self.mark_overflow();
            ClaimError::Capacity
        };

        // A frame too long for the descriptor's 32-bit length field cannot
        // be described, so this conversion is the oversize check.
        let Ok(frame_size) = NonZeroU32::try_from(frame_size) else {
            return Err(mark_overflow());
        };
        // The payload space this claim takes, as the counter's `u64`.
        // Widening a 32-bit size never loses anything.
        let reservation = u64::from(frame_size.get());
        // Payload bytes first, so a payload-capacity failure does not burn a
        // slot.
        let payload_start = mapped.payload_reserved().fetch_add(reservation, Ordering::Relaxed);
        let Some(payload_offset) =
            fitted_offset(payload_start, frame_size.get(), mapped.payload_len)
        else {
            return Err(mark_overflow());
        };

        let claims = mapped.claims().fetch_add(1, Ordering::Relaxed);
        if claims & ANY_CLOSED != 0 {
            // Not an overflow: the channel had already closed when this record
            // was refused.
            return Err(ClaimError::Closed);
        }
        let Some(slot) = self.mapped.table().get(to_usize(claims)) else {
            return Err(mark_overflow());
        };

        // SAFETY: the claim reserved this span for itself, and the check
        // above put it inside the region. Other writers reserve spans
        // that never overlap, and the receiver reads no payload until it
        // sees the committed descriptor, which `finish` writes only by
        // taking this borrow.
        let content = unsafe {
            slice::from_raw_parts_mut(
                mapped.payload_start.add(to_usize(payload_offset)).as_ptr(),
                to_usize(frame_size.get()),
            )
        };
        Ok(FrameMut {
            slot,
            slot_to_commit: SlotState::Committed { offset: payload_offset, len: frame_size }
                .encode(),
            content,
        })
    }

    #[cfg(test)]
    pub fn try_write_frame(&self, frame: &[u8]) -> bool {
        let Some(frame_size) = NonZeroUsize::new(frame.len()) else {
            return false;
        };
        let Ok(mut frame_mut) = self.claim_frame(frame_size) else {
            return false;
        };
        frame_mut.copy_from_slice(frame);
        frame_mut.finish();
        true
    }
}

/// The offset of a `len`-byte frame reserved at `start`, or `None` when it
/// does not fit: the start must be small enough for a descriptor's 32-bit
/// offset, and the frame must end inside the payload area. Both are
/// checked, so if something else scribbled on the counter the claim fails
/// rather than wrapping around into a span outside the region.
fn fitted_offset(start: u64, len: u32, payload_len: u32) -> Option<u32> {
    let offset = u32::try_from(start).ok()?;
    let end = offset.checked_add(len)?;
    (end <= payload_len).then_some(offset)
}

/// An exclusively owned frame, claimed but not yet published.
///
/// [`FrameMut::finish`] is the only way to show the payload to the
/// receiver. Dropping the frame gives the claim up: the slot stays
/// unfinished and the receiver ignores it, as if the writer had died
/// there. The two look identical from the outside, which is why a writer
/// that drops a frame and performs the operation anyway breaks the rule
/// this channel rests on.
#[derive(Debug)]
pub struct FrameMut<'a> {
    slot: &'a AtomicU64,
    slot_to_commit: u64,
    content: &'a mut [u8],
}

impl Deref for FrameMut<'_> {
    type Target = [u8];

    fn deref(&self) -> &Self::Target {
        self.content
    }
}

impl DerefMut for FrameMut<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.content
    }
}

impl FrameMut<'_> {
    /// Commits the frame, making it visible to the receiver.
    ///
    /// A receiver that already sealed the channel may or may not show it,
    /// depending on whether this store lands before the read reaches that
    /// slot. Either answer is truthful, because the operation this record
    /// describes had not happened when the receiver drew its line.
    pub fn finish(self) {
        // Rule 2: `Release` orders every payload write before the
        // descriptor. This writer owns the slot, so a store is enough.
        self.slot.store(self.slot_to_commit, Ordering::Release);
    }
}

/// An exclusively owned abort payload, claimed but not yet published.
///
/// [`AbortFrameMut::finish`] publishes the payload into the channel's abort
/// slot (first writer wins) and sets `GATE_ABORTED`. Dropping without calling
/// `finish` abandons the abort cleanly, leaving the channel open.
#[derive(Debug)]
pub struct AbortFrameMut<'a> {
    claims: &'a AtomicU64,
    abort_slot: &'a AtomicU64,
    slot_to_commit: u64,
    content: &'a mut [u8],
}

impl Deref for AbortFrameMut<'_> {
    type Target = [u8];

    fn deref(&self) -> &Self::Target {
        self.content
    }
}

impl DerefMut for AbortFrameMut<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.content
    }
}

impl AbortFrameMut<'_> {
    /// Commits the abort payload and shuts the channel against further claims.
    ///
    /// First writer wins `abort_slot`; concurrent losers still synchronize with
    /// the winner and ensure `GATE_ABORTED` is visible before returning
    /// (rule 4).
    ///
    /// If a writer dies in the single-instruction window between winning
    /// `abort_slot` and setting `GATE_ABORTED`, `seal` succeeds unless another
    /// writer later aborts, in which case `seal` observes `GATE_ABORTED` with
    /// the first writer's already-committed payload.
    pub fn finish(self) {
        let _ = self.abort_slot.compare_exchange(
            0,
            self.slot_to_commit,
            Ordering::Release,
            Ordering::Acquire,
        );
        self.claims.fetch_or(GATE_ABORTED, Ordering::Release);
    }
}
