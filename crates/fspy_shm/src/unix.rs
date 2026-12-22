//! The Unix implementation. A file is sparse from the start on Unix: setting
//! its length makes a hole.

use core::ptr::{self, NonNull};

use fspy_nostd::{OsCStr, Result, Thin};

/// Shared memory that was created or opened, but isn't mapped by itself.
///
/// Call [`map`](Self::map) to access the bytes. Mappings don't need the handle,
/// so it can be dropped once they exist.
pub struct ShmHandle {
    file: fspy_nostd::OwnedFd,
    size: usize,
}

/// The bytes of the shared memory, mapped into this process for reading and
/// writing.
///
/// The bytes stay mapped until this is dropped, even after the [`ShmHandle`] is
/// dropped and the file is removed. Synchronizing access to them is up to the
/// caller.
///
/// Accessing a byte raises `SIGBUS` if the file has been made shorter than
/// that, or if the byte is the first one written in its page and the disk is
/// full.
pub struct Mapping {
    ptr: NonNull<u8>,
    len: usize,
}

// SAFETY: a mapping owns no thread-affine state. Its bytes are only accessed
// through raw pointers and `as_slice`, whose callers synchronize the access.
unsafe impl Send for Mapping {}
// SAFETY: as above; sharing a `Mapping` does not itself access its bytes.
unsafe impl Sync for Mapping {}

/// Creates a file at `path` as `size` bytes of shared memory, all zero, and
/// returns a handle to it.
///
/// Nothing may exist at `path` yet. Other processes pass the same path to
/// [`open`], so make it absolute if they may have another current directory.
/// The file's mode is `0o600`: only the user who created it can open it.
///
/// The file is sparse, so only the parts that are written take disk space. On a
/// filesystem without sparse files, the whole size may be allocated here.
///
/// A `size` of zero is accepted, but [`map`](ShmHandle::map) then fails.
///
/// # Errors
///
/// Returns the error from creating the file or setting its size. If setting the
/// size fails, the file is removed again.
pub fn create(path: OsCStr<'_, Thin>, size: usize) -> Result<ShmHandle> {
    let file = fspy_nostd::fs::openat(
        fspy_nostd::CWD,
        path,
        fspy_nostd::fs::OFlags::RDWR
            | fspy_nostd::fs::OFlags::CREATE
            | fspy_nostd::fs::OFlags::EXCL
            | fspy_nostd::fs::OFlags::CLOEXEC,
        // Only the creating user may open the mapping.
        fspy_nostd::fs::Mode::RUSR | fspy_nostd::fs::Mode::WUSR,
    )?;

    // Every byte reads as zero because the file is all holes.
    if let Err(error) = fspy_nostd::fs::ftruncate(file.as_fd(), size as u64) {
        // Do not hand the caller an unusable partial file to clean up.
        let _ = remove(path);
        return Err(error);
    }

    Ok(ShmHandle { file, size })
}

/// Opens the shared memory that [`create`] made at `path`, with its current
/// contents.
///
/// This doesn't check that the file came from `create`.
///
/// # Errors
///
/// Returns the error from opening the file or reading its size. After
/// [`remove`], that is [`Error::NOENT`](fspy_nostd::Error::NOENT).
pub fn open(path: OsCStr<'_, Thin>) -> Result<ShmHandle> {
    let file = fspy_nostd::fs::openat(
        fspy_nostd::CWD,
        path,
        fspy_nostd::fs::OFlags::RDWR | fspy_nostd::fs::OFlags::CLOEXEC,
        fspy_nostd::fs::Mode::empty(),
    )?;
    // Nothing in this crate resizes the file after `create`. If something else
    // shrinks it, `map` still succeeds, and accessing a page past the new end
    // raises SIGBUS.
    //
    // A regular file's size is never negative.
    let size =
        crate::file_size_to_len(fspy_nostd::fs::fstat(file.as_fd())?.st_size.cast_unsigned());
    Ok(ShmHandle { file, size })
}

/// Removes the file at `path`, so that [`open`] fails from now on.
///
/// Existing [`ShmHandle`]s and [`Mapping`]s keep working in every process, and
/// the memory is freed when the last of them is dropped.
///
/// # Errors
///
/// Returns the error from removing the file.
pub fn remove(path: OsCStr<'_, Thin>) -> Result<()> {
    fspy_nostd::fs::unlinkat(fspy_nostd::CWD, path, fspy_nostd::fs::AtFlags::empty())
}

impl ShmHandle {
    /// Maps the shared memory into this process.
    ///
    /// Each call makes another mapping of the same bytes.
    ///
    /// # Errors
    ///
    /// Returns the error from mapping the file. Mapping fails if the file is
    /// empty or there is no room for it in the address space.
    pub fn map(&self) -> Result<Mapping> {
        let len = self.size;
        // SAFETY: the address is only a hint, the descriptor remains
        // borrowed, and the resulting shared mapping is owned by `Mapping`.
        // The kernel rejects zero and address-space-exceeding lengths.
        let mapped = unsafe {
            fspy_nostd::mm::mmap(
                ptr::null_mut(),
                len,
                fspy_nostd::mm::ProtFlags::READ | fspy_nostd::mm::ProtFlags::WRITE,
                fspy_nostd::mm::MapFlags::SHARED,
                self.file.as_fd(),
                0,
            )
        }?;
        let Some(ptr) = NonNull::new(mapped.cast()) else {
            // `mmap` reports failure with `MAP_FAILED`, not null, so this is a
            // successful mapping at address zero. Rust references cannot
            // represent it.
            // SAFETY: release that complete mapping before returning an error.
            let _ = unsafe { fspy_nostd::mm::munmap(mapped, len) };
            return Err(fspy_nostd::Error::INVAL);
        };
        // A fault in a shared file mapping reads ahead the pages around it.
        // In this sparse file those are holes, which the fault fills with
        // zeros at the cost of half a millisecond per first-touched page on
        // Linux, so turn read-ahead off. It is only advice: the mapping
        // works the same without it, so a refusal is ignored.
        // SAFETY: this is the complete mapping just established above.
        let _ = unsafe { fspy_nostd::mm::madvise(mapped, len, fspy_nostd::mm::Advice::Random) };
        Ok(Mapping { ptr, len })
    }
}

impl Drop for Mapping {
    fn drop(&mut self) {
        // SAFETY: this is the complete mapping owned by `self`, and dropping
        // it proves that no safe borrow through `self` remains.
        let _ = unsafe { fspy_nostd::mm::munmap(self.ptr.as_ptr().cast(), self.len) };
    }
}

#[expect(clippy::len_without_is_empty, reason = "shared-memory mappings are always non-empty")]
impl Mapping {
    /// Returns the length in bytes, which is never zero. It is the size of the
    /// file when it was created or opened.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.len
    }

    /// Returns a pointer to the first byte.
    ///
    /// It is aligned to the page size and can be used to read and write
    /// [`len`](Self::len) bytes until the mapping is dropped.
    #[must_use]
    pub const fn as_ptr(&self) -> *mut u8 {
        self.ptr.as_ptr()
    }

    /// Returns the bytes as a slice.
    ///
    /// # Safety
    ///
    /// No thread in any process may write to the bytes while the slice is
    /// borrowed, and nothing may shorten the file.
    #[must_use]
    pub const unsafe fn as_slice(&self) -> &[u8] {
        // SAFETY: The mapping is valid for its full length, which fits the
        // virtual address space and is therefore far below the `isize::MAX`
        // slice bound on every supported 64-bit target, and the caller
        // guarantees that it is not mutated while the slice is borrowed.
        unsafe { core::slice::from_raw_parts(self.as_ptr().cast_const(), self.len()) }
    }
}
