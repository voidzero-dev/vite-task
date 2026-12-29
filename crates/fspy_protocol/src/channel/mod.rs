//! Fast typed mpsc IPC channel implementation based on shared memory.
//!
//! The channel is crash-tolerant and nonblocking on both ends: any sender
//! process may die (or keep running) at any point without preventing the
//! receiver from closing the channel and reading every committed record.
//! Both serialization and deserialization use `wincode` and are owned by this
//! module, keyed by a [`ChannelProtocol`] type so senders and receivers agree
//! on the wire schema at compile time. See the `shm_io` module for the
//! underlying raw-frame protocol.

mod shm_io;

use core::{alloc::Allocator, fmt, marker::PhantomData, mem::MaybeUninit, num::NonZeroUsize};
#[cfg(not(target_os = "none"))]
use std::{env::temp_dir, ffi::OsStr, io, iter::FusedIterator, path::PathBuf};

#[cfg(not(target_os = "none"))]
use fspy_os::{Fat, OsCString};
use fspy_shm::Mapping;
#[cfg(not(target_os = "none"))]
use fspy_shm::ShmHandle;
use shm_io::ShmWriter;
#[cfg(not(target_os = "none"))]
use shm_io::{AbortFrame, SealError, ShmReader};
#[cfg(not(target_os = "none"))]
use uuid::Uuid;
use wincode::{
    SchemaRead, SchemaWrite, Serialize as _,
    config::{Config, DefaultConfig},
    error::{ReadResult, WriteResult},
    io::{Reader as WincodeReader, Writer as WincodeWriter},
};

use crate::access::IpcStr;

/// Wire schema for a typed IPC channel.
///
/// Both [`Self::Record`] and [`Self::Loss`] may borrow from the channel's
/// shared mapping on the receiving end (zero-copy) and from caller stack or
/// arena buffers on the sending end (`no_std`-compatible, zero heap
/// allocation).
pub trait ChannelProtocol {
    /// Record type carried through [`Sender::send`] and yielded by
    /// [`RecordReader::iter`].
    type Record<'a>: SchemaWrite<DefaultConfig, Src = Self::Record<'a>>
        + SchemaRead<'a, DefaultConfig, Dst = Self::Record<'a>>;

    /// Structured loss reason carried through [`Sender::report_loss`] and
    /// decoded via [`LossReport::decode`].
    type Loss<'a>: SchemaWrite<DefaultConfig, Src = Self::Loss<'a>>
        + SchemaRead<'a, DefaultConfig, Dst = Self::Loss<'a>>;
}

/// Prefix of shared-memory backing file names inside the system temporary
/// directory.
///
/// The files sit directly in the temporary directory. A shared subdirectory
/// would belong to whichever user created it first and block everyone else;
/// uniquely named `0o600` files in the sticky-bit temp directory avoid that.
#[cfg(not(target_os = "none"))]
const SHM_BACKING_PREFIX: &str = "fspy-";

/// Descriptor slots in every channel, one per record.
///
/// Fixed here so both ends agree on it without carrying it between them.
/// At the 4 GiB a tracked run gets it is one 8-byte slot per 56 payload
/// bytes, and records run a few hundred bytes each, so payload space runs
/// out long before slots do. The table is sparse address space until the
/// slots are claimed, so a channel pays only for the ones it uses.
const SLOTS: usize = 1 << 26;

/// Serializable configuration to create channel senders for protocol `P`.
///
/// A conf is a view: it borrows the path the [`Receiver`] owns (or, in a
/// receiving process, the payload bytes it was deserialized from), so
/// materializing and serializing one allocates nothing.
pub struct ChannelConf<'a, P> {
    shm_id: &'a IpcStr,
    _protocol: PhantomData<fn() -> P>,
}

impl<P> Clone for ChannelConf<'_, P> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<P> Copy for ChannelConf<'_, P> {}

impl<P> fmt::Debug for ChannelConf<'_, P> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ChannelConf").field("shm_id", &self.shm_id).finish()
    }
}

// SAFETY: Delegates directly to `&IpcStr`'s `SchemaWrite` impl; `PhantomData`
// contributes zero bytes to the wire format.
unsafe impl<C: Config, P> SchemaWrite<C> for ChannelConf<'_, P> {
    type Src = Self;

    fn size_of(src: &Self::Src) -> WriteResult<usize> {
        <&IpcStr as SchemaWrite<C>>::size_of(&src.shm_id)
    }

    fn write(writer: impl WincodeWriter, src: &Self::Src) -> WriteResult<()> {
        <&IpcStr as SchemaWrite<C>>::write(writer, &src.shm_id)
    }
}

// SAFETY: Delegates directly to `&IpcStr`'s `SchemaRead` impl; `dst` is fully
// initialized on `Ok`.
unsafe impl<'de, C: Config, P> SchemaRead<'de, C> for ChannelConf<'de, P> {
    type Dst = Self;

    fn read(
        mut reader: impl WincodeReader<'de>,
        dst: &mut MaybeUninit<Self::Dst>,
    ) -> ReadResult<()> {
        let shm_id: &'de IpcStr = <&IpcStr as SchemaRead<'de, C>>::get(&mut reader)?;
        dst.write(Self { shm_id, _protocol: PhantomData });
        Ok(())
    }
}

/// Creates a typed mpsc IPC channel and returns its receiver. [`Receiver::conf`]
/// derives the serializable configuration that other processes use to create
/// senders.
#[cfg(not(target_os = "none"))]
pub fn channel<P: ChannelProtocol, A: Allocator>(
    capacity: usize,
    allocator: A,
) -> io::Result<Receiver<P, A>> {
    let shm_path = shm_backing_path()?;
    let shm_id = Box::<IpcStr>::from(shm_path.as_os_str());
    let shm_c_path = os_c_string(shm_path.as_os_str(), allocator)?;
    let handle =
        fspy_shm::create(shm_c_path.as_c_str().as_thin(), capacity).map_err(shm_error_to_io)?;
    // The keeper exists from here on, so every error path below cleans up.
    let keeper = ShmKeeper { path: shm_c_path };
    let mapping = handle.map().map_err(shm_error_to_io)?;

    // Prove the region can host the protocol — the same fallible attach
    // senders perform — so a size the two halves do not fit in fails the
    // task now, not at its first record.
    // SAFETY: the region was just created zero-initialized and is only
    // accessed through the `shm_io` protocol.
    if unsafe { ShmWriter::new(&mapping, SLOTS) }.is_none() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "the shared-memory capacity has no room for the descriptor table",
        ));
    }

    Ok(Receiver { keeper, shm_id, handle, mapping, _protocol: PhantomData })
}

/// Encodes `path` as an owned NUL-terminated platform C string.
#[cfg(not(target_os = "none"))]
fn os_c_string<A: Allocator>(path: &OsStr, allocator: A) -> io::Result<OsCString<Fat, A>> {
    let mut units = os_units(path, allocator);
    units.push(0);
    OsCString::from_vec_with_nul(units)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "path contains NUL"))
}

#[cfg(unix)]
fn os_units<A: Allocator>(path: &OsStr, allocator: A) -> Vec<u8, A> {
    use std::os::unix::ffi::OsStrExt as _;

    let mut units = Vec::with_capacity_in(path.len() + 1, allocator);
    units.extend_from_slice(path.as_bytes());
    units
}

#[cfg(windows)]
fn os_units<A: Allocator>(path: &OsStr, allocator: A) -> Vec<u16, A> {
    use std::os::windows::ffi::OsStrExt as _;

    let mut units = Vec::with_capacity_in(path.len() + 1, allocator);
    for unit in path.encode_wide() {
        units.push(unit);
    }
    units
}

#[cfg(unix)]
fn shm_error_to_io(error: fspy_os::Error) -> io::Error {
    io::Error::from_raw_os_error(error.raw_os_error())
}

#[cfg(windows)]
fn shm_error_to_io(error: fspy_os::Error) -> io::Error {
    io::Error::from_raw_os_error(error.raw_os_error().cast_signed())
}

/// Returns a fresh absolute path for a shared-memory backing file.
#[cfg(not(target_os = "none"))]
fn shm_backing_path() -> io::Result<PathBuf> {
    // `temp_dir` reflects `TMPDIR` verbatim, which may be relative. The path
    // travels to processes with other working directories, so resolve it
    // against the creator's current directory first.
    let path = std::path::absolute(temp_dir())?
        .join(format!("{SHM_BACKING_PREFIX}{}.shm", Uuid::new_v4().simple()));
    #[cfg(windows)]
    let path = to_verbatim_if_long(path)?;
    Ok(path)
}

/// Converts long paths to verbatim (`\\?\`) form up front, so every later use
/// of the path — creation here, opening in any process, removal — stays clear
/// of the legacy `MAX_PATH` limit without relying on the system's long-path
/// opt-in, which the arbitrary processes opening shared memory could not
/// count on anyway.
#[cfg(windows)]
fn to_verbatim_if_long(path: PathBuf) -> io::Result<PathBuf> {
    use std::os::windows::ffi::OsStrExt as _;

    use omnipath::windows::WinPathExt as _;

    // The length at which std's own Windows path conversion switches to a
    // verbatim path.
    const VERBATIM_THRESHOLD: usize = 248;

    if path.as_os_str().encode_wide().count() >= VERBATIM_THRESHOLD {
        return path.to_verbatim();
    }
    Ok(path)
}

/// Keeps the shared memory's backing path alive and removes it on drop.
///
/// Removal is cleanup, not a stop signal: later opens fail, but existing
/// handles and mappings keep reading and writing; see [`fspy_shm::remove`].
#[cfg(not(target_os = "none"))]
struct ShmKeeper<A: Allocator> {
    path: OsCString<Fat, A>,
}

#[cfg(not(target_os = "none"))]
impl<A: Allocator> Drop for ShmKeeper<A> {
    fn drop(&mut self) {
        let _ = fspy_shm::remove(self.path.as_c_str().as_thin());
    }
}

impl<P: ChannelProtocol> ChannelConf<'_, P> {
    /// Creates a sender. If the channel is already closed, the sender does
    /// nothing, like one whose channel closes later.
    ///
    /// Never blocks. The channel is closed when the receiver removed the
    /// backing file, or any close gate (receiver seal, capacity overflow, or
    /// prior writer abort) is already set. In all cases further records would
    /// either land past the receiver's boundary or into a channel the receiver
    /// will reject. Nothing is printed about it: that would corrupt the output
    /// of the program this process runs.
    ///
    /// # Panics
    ///
    /// When the channel is there but cannot be attached to: its path is
    /// unreadable, the file refuses to open or map, or the region cannot
    /// hold the protocol. A process with no sender has no way to tell the
    /// receiver it recorded nothing, so it stops here.
    #[must_use]
    pub fn sender<A: Allocator>(&self, allocator: A) -> Sender<P> {
        // The allocation is transient: the decoded path only has to outlive
        // the open call below, and dropping it hands the space back to a
        // bump allocator, whose most recent allocation it is.
        let shm_path = self
            .shm_id
            .to_os_c_string_in(allocator)
            .expect("the channel's shared-memory path is not a valid C string");
        let mapping = match fspy_shm::open(shm_path.as_c_str().as_thin()) {
            Ok(handle) => handle.map().expect("cannot map the shared-memory channel"),
            Err(error) => {
                // The receiver removed the backing file, so it has already
                // stopped collecting.
                if error == fspy_os::Error::NOENT {
                    return Sender { writer: None, _protocol: PhantomData };
                }
                panic!("cannot open the shared-memory channel: {error:?}");
            }
        };
        // SAFETY: `mapping` is a freshly mapped shared memory region created
        // zero-initialized by `channel` and accessed only through the
        // `shm_io` protocol by every attached process.
        let writer = unsafe { ShmWriter::new(mapping, SLOTS) }
            .expect("the shared-memory region cannot hold the channel");
        // The channel is already closed (sealed by the receiver, overflowed,
        // or aborted by an earlier sender).
        let writer = (!writer.is_closed()).then_some(writer);
        Sender { writer, _protocol: PhantomData }
    }
}

pub struct Sender<P> {
    /// `None` if the channel was already closed when this sender attached.
    writer: Option<ShmWriter<Mapping>>,
    _protocol: PhantomData<fn() -> P>,
}

impl<P: ChannelProtocol> Sender<P> {
    /// Reports that this sender could not record an operation it is about to
    /// perform, recording `loss` on the channel and shutting it against
    /// further claims.
    ///
    /// Must be called before performing the unrecorded operation. The first
    /// loss reported wins; the receiver's close then fails with
    /// [`CloseError::Reported`]. If the channel has no room left for the
    /// serialized loss payload, the channel marks capacity overflow so close
    /// fails with [`CloseError::Capacity`] instead of silently dropping the
    /// loss. If the channel is already closed (sealed, overflowed, or already
    /// aborted), this is a no-op: an earlier failure will already fail close,
    /// and a call after the receiver sealed describes an operation performed
    /// past the receiver's boundary, so dropping it is right under the
    /// publish-before-act rule.
    ///
    /// # Panics
    ///
    /// When `loss` cannot report its serialized size or disagrees with the
    /// bytes it writes.
    pub fn report_loss(&self, loss: &P::Loss<'_>) {
        let Some(writer) = &self.writer else {
            return;
        };
        let serialized_size = <P::Loss<'_>>::serialized_size(loss)
            .expect("a loss record cannot report its serialized size");
        let frame_size = usize::try_from(serialized_size).unwrap_or(usize::MAX);
        let Ok(mut frame) = writer.claim_abort(frame_size) else {
            return;
        };
        let mut buf: &mut [u8] = &mut frame;
        <P::Loss<'_>>::serialize_into(&mut buf, loss)
            .expect("a loss record will not serialize into its own frame");
        assert!(buf.is_empty(), "a loss record wrote fewer bytes than the size it reported");
        frame.finish();
    }

    /// Serializes one record into a committed frame.
    ///
    /// A claim the channel refuses is skipped: either the channel has already
    /// closed, or the region is full and the failed claim already set the
    /// overflow gate so the receiver will reject the trace.
    ///
    /// # Panics
    ///
    /// When the record's serialized size is zero or disagrees with the bytes
    /// it writes. Nothing a valid codec produces can cause that, so it
    /// indicates a bug in the record schema.
    pub fn send(&self, value: &P::Record<'_>) {
        let Some(writer) = &self.writer else {
            return;
        };
        let serialized_size = <P::Record<'_>>::serialized_size(value)
            .expect("a record cannot report its serialized size");
        let frame_size = usize::try_from(serialized_size)
            .ok()
            .and_then(NonZeroUsize::new)
            .expect("a record reports a serialized size of zero, or one no frame could hold");
        let Ok(mut frame) = writer.claim_frame(frame_size) else {
            return;
        };
        let mut buf: &mut [u8] = &mut frame;
        <P::Record<'_>>::serialize_into(&mut buf, value)
            .expect("a record will not serialize into its own frame");
        assert!(buf.is_empty(), "a record wrote fewer bytes than the size it reported");
        frame.finish();
    }
}

// SAFETY: `Sender` only accesses the shared mapping through the `shm_io`
// protocol, which synchronizes concurrent writers and the receiver with
// atomic operations; the mapping's address is stable and independently owned.
unsafe impl<P> Send for Sender<P> {}

// SAFETY: see the `Send` impl; `ShmWriter`'s shared-reference API is
// internally synchronized by the protocol.
unsafe impl<P> Sync for Sender<P> {}

/// Reads the committed records of a sealed channel, deserializing each
/// committed frame on demand straight out of the shared mapping.
///
/// The shared mapping stays alive (and mapped) until this value drops.
#[cfg(not(target_os = "none"))]
pub struct RecordReader<P> {
    inner: ShmReader<Mapping>,
    _protocol: PhantomData<fn() -> P>,
}

#[cfg(not(target_os = "none"))]
impl<P> fmt::Debug for RecordReader<P> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RecordReader").field("inner", &self.inner).finish()
    }
}

#[cfg(not(target_os = "none"))]
impl<P: ChannelProtocol> RecordReader<P> {
    /// Iterates over every committed record in claim order, deserializing
    /// directly from the shared mapping without copying.
    #[must_use]
    pub const fn iter(&self) -> RecordIter<'_, P> {
        RecordIter { inner: self.inner.iter(), _protocol: PhantomData }
    }
}

/// Iterator over a [`RecordReader`]'s committed records in claim order.
#[cfg(not(target_os = "none"))]
pub struct RecordIter<'a, P> {
    inner: shm_io::Iter<'a>,
    _protocol: PhantomData<fn() -> P>,
}

#[cfg(not(target_os = "none"))]
impl<'a, P: ChannelProtocol> Iterator for RecordIter<'a, P> {
    type Item = P::Record<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        let frame = self.inner.next()?;
        Some(
            wincode::deserialize_exact::<P::Record<'a>>(frame)
                .expect("committed frames are complete under the channel protocol"),
        )
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.inner.size_hint()
    }
}

#[cfg(not(target_os = "none"))]
impl<P: ChannelProtocol> FusedIterator for RecordIter<'_, P> {}

#[cfg(not(target_os = "none"))]
impl<'a, P: ChannelProtocol> IntoIterator for &'a RecordReader<P> {
    type IntoIter = RecordIter<'a, P>;
    type Item = P::Record<'a>;

    fn into_iter(self) -> RecordIter<'a, P> {
        self.iter()
    }
}

/// The unique receiver side of a typed IPC channel.
///
/// Holds the shared memory and its backing file alive for as long as senders
/// may attach; [`Receiver::close`] (or dropping) removes the backing file.
#[cfg(not(target_os = "none"))]
pub struct Receiver<P, A: Allocator> {
    /// Keeps the shared memory's backing file alive for as long as senders
    /// may attach.
    keeper: ShmKeeper<A>,
    /// The backing file's path as [`ChannelConf::shm_id`] carries it.
    shm_id: Box<IpcStr>,
    /// Maps the region again for senders in this process.
    handle: ShmHandle,
    mapping: Mapping,
    _protocol: PhantomData<fn() -> P>,
}

// SAFETY: `Receiver` only holds the mapping and the handle that maps it; it
// accesses the mapping exclusively through the `shm_io` protocol in `close`,
// which synchronizes with senders via atomic operations. The mapping's
// address is stable and independently owned.
#[cfg(not(target_os = "none"))]
unsafe impl<P, A: Allocator + Send> Send for Receiver<P, A> {}

// SAFETY: see the `Send` impl.
#[cfg(not(target_os = "none"))]
unsafe impl<P, A: Allocator + Sync> Sync for Receiver<P, A> {}

#[cfg(not(target_os = "none"))]
impl<P: ChannelProtocol, A: Allocator> Receiver<P, A> {
    /// Returns the serializable configuration other processes pass to
    /// [`ChannelConf::sender`], borrowing this receiver's storage.
    #[must_use]
    pub fn conf(&self) -> ChannelConf<'_, P> {
        ChannelConf { shm_id: &self.shm_id, _protocol: PhantomData }
    }

    /// Creates a sender in this process.
    ///
    /// The sender maps the region separately, so like a sender in another
    /// process it stays usable after the receiver closes; its claims are
    /// refused from then on.
    ///
    /// # Errors
    ///
    /// When the region cannot be mapped again.
    ///
    /// # Panics
    ///
    /// When the region cannot hold the protocol, which [`channel`] proved
    /// it could.
    pub fn sender(&self) -> io::Result<Sender<P>> {
        let mapping = self.handle.map().map_err(shm_error_to_io)?;
        // SAFETY: `mapping` maps the region `channel` created
        // zero-initialized and accessed only through the `shm_io` protocol
        // since.
        let writer = unsafe { ShmWriter::new(mapping, SLOTS) }
            .expect("the shared-memory region cannot hold the channel");
        Ok(Sender { writer: Some(writer), _protocol: PhantomData })
    }

    /// Closes the channel and returns every committed record, borrowed from
    /// the shared mapping that moves into the returned [`RecordReader`].
    ///
    /// Never blocks on senders: it reads the claim counter once, which
    /// fixes how far reading goes, and shuts the seal gate so no later claim
    /// succeeds. Committed records become readable in place. A sender that
    /// was still filling a frame keeps running, and its record may or may
    /// not appear depending on whether it commits before the read reaches
    /// that slot — either way the operation it describes happens after the
    /// receiver stopped collecting. The mapping is released when the
    /// returned [`RecordReader`] drops.
    ///
    /// # Errors
    ///
    /// [`CloseError`] when records were lost — either because the channel ran
    /// out of room ([`CloseError::Capacity`]) or because a sender explicitly
    /// called [`Sender::report_loss`] ([`CloseError::Reported`]). There is no
    /// complete set of records then, so none are handed back.
    ///
    /// # Panics
    ///
    /// When the region cannot hold the protocol, which [`channel`] proved
    /// it could before any sender saw it.
    pub fn close(self) -> Result<RecordReader<P>, CloseError<P>> {
        let Self { keeper, shm_id: _, handle, mapping, _protocol } = self;
        drop(handle);
        // SAFETY: `mapping` was created zero-initialized by `channel`, its
        // address is stable and independently owned, and all attached
        // processes access it only through the `shm_io` protocol.
        let sealed = unsafe { ShmReader::seal(mapping, SLOTS) };
        // Remove the backing file only after the gate is shut. A process
        // that attaches in between finds a closed channel and gives up
        // cleanly; one that found the file already gone could not attach at
        // all, and so could not report whatever it then failed to record.
        drop(keeper);
        match sealed {
            Ok(inner) => Ok(RecordReader { inner, _protocol: PhantomData }),
            Err(SealError::Capacity) => Err(CloseError::Capacity),
            Err(SealError::Aborted(frame)) => {
                Err(CloseError::Reported(LossReport { frame, _protocol: PhantomData }))
            }
            Err(SealError::AlreadySealed) => {
                panic!("the unique receiver cannot have already sealed the channel")
            }
            Err(SealError::UnsupportedRegion) => {
                panic!("the shared-memory region cannot hold the channel")
            }
        }
    }
}

/// A loss payload reported by a sender through [`Sender::report_loss`].
///
/// Owns the shared-memory mapping so [`Self::decode`] can deserialize
/// borrowed views directly in place without copying; drop this value once the
/// decoded reason has been inspected or converted to owned data to release the
/// mapping.
#[cfg(not(target_os = "none"))]
pub struct LossReport<P> {
    frame: AbortFrame<Mapping>,
    _protocol: PhantomData<fn() -> P>,
}

#[cfg(not(target_os = "none"))]
impl<P> fmt::Debug for LossReport<P> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LossReport").field("frame", &self.frame).finish()
    }
}

#[cfg(not(target_os = "none"))]
impl<P: ChannelProtocol> LossReport<P> {
    /// Decodes the wincode-encoded loss payload straight out of shared memory.
    ///
    /// # Panics
    ///
    /// When the committed abort frame does not decode as `P::Loss<'_>`, which
    /// cannot happen when every writer uses [`Sender::report_loss`].
    #[must_use]
    pub fn decode(&self) -> P::Loss<'_> {
        wincode::deserialize_exact::<P::Loss<'_>>(self.frame.as_bytes())
            .expect("committed abort frame is complete under the channel protocol")
    }
}

/// Why [`Receiver::close`] could not hand back a complete set of records.
#[derive(thiserror::Error)]
#[cfg(not(target_os = "none"))]
pub enum CloseError<P> {
    /// A sender ran out of room in the shared-memory region (descriptor slots,
    /// payload bytes, or the 32-bit single-frame limit).
    #[error("a sender ran out of room in the shared-memory channel")]
    Capacity,
    /// A sender explicitly reported that it could not record an operation via
    /// [`Sender::report_loss`], carrying its wincode-encoded payload.
    #[error("a sender reported that records were lost")]
    Reported(LossReport<P>),
}

#[cfg(not(target_os = "none"))]
impl<P> fmt::Debug for CloseError<P> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Capacity => f.write_str("Capacity"),
            Self::Reported(report) => f.debug_tuple("Reported").field(report).finish(),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{alloc::Global, ffi::OsString, fs, num::NonZeroUsize};

    use assert2::assert;
    use bstr::B;
    use fspy_subprocess_test::command_for_fn;

    use super::*;
    use crate::access::{AccessProtocol, Path, PathAccess};

    /// Simple protocol carrying `u16` records and `&str` loss reasons for
    /// channel-level unit tests.
    struct U16Protocol;
    impl ChannelProtocol for U16Protocol {
        type Loss<'a> = &'a str;
        type Record<'a> = u16;
    }

    /// Protocol with a zero-sized loss type to verify 0-byte wincode aborts.
    struct UnitLossProtocol;
    impl ChannelProtocol for UnitLossProtocol {
        type Loss<'a> = ();
        type Record<'a> = u16;
    }

    /// A gibibyte, which clears the table's half of sparse address space
    /// and leaves the rest for payloads. None of it costs real memory
    /// until something is written there.
    const CAPACITY: usize = 1 << 30;

    /// A capacity with no room for the table has to fail here, at
    /// creation. Everything downstream treats the region as able to host
    /// the protocol: `sender` panics when it cannot, and so does
    /// `Receiver::close`.
    #[test]
    fn a_capacity_too_small_for_the_table_fails_the_channel() {
        // The counters alone need twenty-four bytes, and the table needs eight
        // per slot on top.
        let Err(error) = channel::<U16Protocol, _>(8, Global) else {
            panic!("a region too small for the protocol made a channel");
        };
        assert!(error.kind() == io::ErrorKind::InvalidInput);
    }

    /// The shared-memory path is generated absolute, so a sender in a process
    /// with a different working directory and a relative temporary directory
    /// must still attach.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn sender_ignores_changed_temp_and_working_directory() {
        let receiver = channel::<U16Protocol, _>(CAPACITY, Global).unwrap();
        let conf = wincode::serialize(&receiver.conf()).unwrap();
        let changed_cwd = temp_dir().join(format!("fspy-ipc-changed-cwd-{}", Uuid::new_v4()));
        fs::create_dir(&changed_cwd).unwrap();

        let mut command = command_for_fn!(conf, |conf: Vec<u8>| {
            let conf: ChannelConf<'_, U16Protocol> = wincode::deserialize(&conf).unwrap();
            let sender = conf.sender(Global);
            sender.send(&42);
        });
        command.cwd = changed_cwd.clone();
        for name in ["TMPDIR", "TMP", "TEMP"] {
            command.envs.insert(OsString::from(name), OsString::from("changed-relative-tmp"));
        }
        let succeeded = std::process::Command::from(command).status().unwrap().success();
        fs::remove_dir(changed_cwd).unwrap();
        assert!(succeeded);

        let records = receiver.close().unwrap();
        assert!(records.iter().collect::<Vec<_>>() == [42]);
    }

    /// `Sender::send` and `RecordReader::iter` round-trip borrowed `PathAccess`
    /// records end to end without copying paths out of shared memory.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn sender_round_trips_records() {
        let receiver = channel::<AccessProtocol, _>(CAPACITY, Global).unwrap();
        let sender = receiver.conf().sender(Global);
        #[cfg(unix)]
        let owned = ["/tmp/one", "/tmp/two/three"];
        #[cfg(windows)]
        let owned = [r"C:\tmp\one", r"C:\tmp\two\three"];
        let owned = owned.map(Box::<IpcStr>::from);
        let paths = [Path::from_ipc_str(&owned[0]), Path::from_ipc_str(&owned[1])];

        let [source, target] = paths;
        let accesses = [
            PathAccess::Read(source),
            PathAccess::Read(target),
            PathAccess::Move { source, target },
            PathAccess::Copy { source, target },
        ];

        for access in &accesses {
            sender.send(access);
        }
        drop(sender);

        let records = receiver.close().unwrap();
        let mut iter = records.iter();
        for access in accesses {
            assert!(iter.next().unwrap() == access);
        }
        assert!(iter.next().is_none());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn report_loss_returns_reported_close_error() {
        let receiver = channel::<U16Protocol, _>(CAPACITY, Global).unwrap();
        let sender = receiver.conf().sender(Global);
        sender.send(&7);
        sender.report_loss(&"unsupported child");
        // New senders see the closed gate and give up without attaching.
        assert!(receiver.conf().sender(Global).writer.is_none());
        let Err(CloseError::Reported(report)) = receiver.close() else {
            panic!("expected CloseError::Reported");
        };
        assert!(report.decode() == "unsupported child");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn report_loss_across_processes_round_trips_payload() {
        let receiver = channel::<U16Protocol, _>(CAPACITY, Global).unwrap();
        let conf = wincode::serialize(&receiver.conf()).unwrap();
        let cmd = command_for_fn!(conf, |conf: Vec<u8>| {
            let conf: ChannelConf<'_, U16Protocol> = wincode::deserialize(&conf).unwrap();
            let sender = conf.sender(Global);
            sender.send(&1);
            sender.report_loss(&"cross-process loss");
        });
        assert!(std::process::Command::from(cmd).status().unwrap().success());

        let Err(CloseError::Reported(report)) = receiver.close() else {
            panic!("expected CloseError::Reported");
        };
        assert!(report.decode() == "cross-process loss");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn report_loss_supports_zero_sized_payload() {
        let receiver = channel::<UnitLossProtocol, _>(CAPACITY, Global).unwrap();
        let sender = receiver.conf().sender(Global);
        sender.report_loss(&());
        let Err(CloseError::Reported(report)) = receiver.close() else {
            panic!("expected CloseError::Reported");
        };
        assert!(report.decode() == ());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn capacity_exhaustion_returns_capacity_close_error() {
        // Descriptor table (512 MiB) + 24-byte counters + 4 bytes of payload
        // room: fits two u16 records (4 bytes) and overflows on the third.
        let receiver = channel::<U16Protocol, _>(SLOTS * 8 + 28, Global).unwrap();
        let sender = receiver.conf().sender(Global);
        sender.send(&1);
        sender.send(&2);
        sender.send(&3);
        assert!(matches!(receiver.close(), Err(CloseError::Capacity)));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn report_loss_when_region_full_falls_back_to_capacity() {
        // Descriptor table (512 MiB) + 24-byte counters + 4 bytes of payload
        // room: not enough for a longer wincode-encoded `&str` loss reason, so
        // it must still report Capacity.
        let receiver = channel::<U16Protocol, _>(SLOTS * 8 + 28, Global).unwrap();
        let sender = receiver.conf().sender(Global);
        sender.report_loss(&"longer than four bytes");
        assert!(matches!(receiver.close(), Err(CloseError::Capacity)));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn smoke() {
        let receiver = channel::<U16Protocol, _>(CAPACITY, Global).unwrap();
        let conf = wincode::serialize(&receiver.conf()).unwrap();
        let cmd = command_for_fn!(conf, |conf: Vec<u8>| {
            let conf: ChannelConf<'_, U16Protocol> = wincode::deserialize(&conf).unwrap();
            let sender = conf.sender(Global);
            sender.send(&42);
        });
        assert!(std::process::Command::from(cmd).status().unwrap().success());

        let records = receiver.close().unwrap();
        let mut iter = records.iter();

        assert!(iter.next().unwrap() == 42);
        assert!(iter.next().is_none());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[expect(clippy::print_stdout, reason = "test diagnostics")]
    async fn new_senders_after_close_do_nothing() {
        let receiver = channel::<U16Protocol, _>(CAPACITY, Global).unwrap();
        let conf = wincode::serialize(&receiver.conf()).unwrap();
        let _records = receiver.close().unwrap();

        let cmd = command_for_fn!(conf, |conf: Vec<u8>| {
            let conf: ChannelConf<'_, U16Protocol> = wincode::deserialize(&conf).unwrap();
            let sender = conf.sender(Global);
            sender.send(&1);
            sender.report_loss(&"after the close");
            print!("{}", sender.writer.is_some());
        });
        let output = std::process::Command::from(cmd).output().unwrap();
        assert!(B(&output.stdout) == B("false"));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[expect(clippy::print_stdout, reason = "test diagnostics")]
    async fn new_senders_after_receiver_dropped_do_nothing() {
        let receiver = channel::<U16Protocol, _>(CAPACITY, Global).unwrap();
        let conf = wincode::serialize(&receiver.conf()).unwrap();
        drop(receiver);

        let cmd = command_for_fn!(conf, |conf: Vec<u8>| {
            let conf: ChannelConf<'_, U16Protocol> = wincode::deserialize(&conf).unwrap();
            let sender = conf.sender(Global);
            sender.send(&1);
            sender.report_loss(&"after the close");
            print!("{}", sender.writer.is_some());
        });
        let output = std::process::Command::from(cmd).output().unwrap();
        assert!(B(&output.stdout) == B("false"));
    }

    /// A sender that attached before close keeps its mapping but cannot
    /// claim any new frame afterwards.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn attached_sender_cannot_claim_after_close() {
        let receiver = channel::<U16Protocol, _>(CAPACITY, Global).unwrap();
        let sender = receiver.conf().sender(Global);
        sender.send(&42);

        let records = receiver.close().unwrap();
        assert!(records.iter().next().unwrap() == 42);

        assert!(
            sender.writer.as_ref().unwrap().claim_frame(NonZeroUsize::new(2).unwrap()).unwrap_err()
                == shm_io::ClaimError::Closed
        );
    }

    /// A sender the receiver creates in its own process writes into the
    /// same region as senders in other processes, and like an attached
    /// sender it outlives the close with every claim refused.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn receiver_sender_shares_the_region_with_other_processes() {
        let receiver = channel::<U16Protocol, _>(CAPACITY, Global).unwrap();
        let local_sender = receiver.sender().unwrap();
        local_sender.send(&42);

        let conf = wincode::serialize(&receiver.conf()).unwrap();
        let cmd = command_for_fn!(conf, |conf: Vec<u8>| {
            let conf: ChannelConf<'_, U16Protocol> = wincode::deserialize(&conf).unwrap();
            let sender = conf.sender(Global);
            sender.send(&24);
        });
        assert!(std::process::Command::from(cmd).status().unwrap().success());

        let records = receiver.close().unwrap();
        assert!(records.iter().collect::<Vec<_>>() == [42, 24]);

        assert!(
            local_sender
                .writer
                .as_ref()
                .unwrap()
                .claim_frame(NonZeroUsize::new(2).unwrap())
                .unwrap_err()
                == shm_io::ClaimError::Closed
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn concurrent_senders() {
        let receiver = channel::<U16Protocol, _>(CAPACITY, Global).unwrap();
        let conf = wincode::serialize(&receiver.conf()).unwrap();
        for i in 0u16..200 {
            let cmd = command_for_fn!((conf.clone(), i), |(conf, i): (Vec<u8>, u16)| {
                let conf: ChannelConf<'_, U16Protocol> = wincode::deserialize(&conf).unwrap();
                let sender = conf.sender(Global);
                sender.send(&i);
            });
            let output = std::process::Command::from(cmd).output().unwrap();
            assert!(
                output.status.success(),
                "Failed to send in iteration {}: {:?}",
                i,
                B(&output.stderr)
            );
        }
        let records = receiver.close().unwrap();
        let mut received_values: Vec<u16> = records.iter().collect();
        received_values.sort_unstable();
        assert!(received_values == (0u16..200).collect::<Vec<u16>>());
    }
}
