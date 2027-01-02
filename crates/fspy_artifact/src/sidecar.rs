//! Artifacts shipped as files next to the binary.

use std::{
    fs, io,
    mem::offset_of,
    path::PathBuf,
    ptr,
    str::{self, Utf8Error},
};

use crate::module_path::module_path;

/// What the binary stores about an artifact that's shipped next to it.
///
/// `extract` finds slots in a built binary by [`Slot::MAGIC`], so the layout is
/// fixed and has no pointers.
#[repr(C)]
pub struct Slot {
    magic: [u8; Self::MAGIC.len()],
    /// [`Slot::NOT_EXTRACTED`] or [`Slot::EXTRACTED`]. Only this and
    /// `source` change after the binary is built.
    state: u8,
    /// Whether the file is spawned, 0 or 1.
    executable: u8,
    /// The file's name next to the binary, padded with zeros.
    file_name: [u8; 64],
    /// The absolute path that the file had when the binary was compiled,
    /// padded with zeros. All zeros once extracted.
    source: [u8; Self::SOURCE_CAPACITY],
}

impl Slot {
    pub(crate) const EXECUTABLE_OFFSET: usize = offset_of!(Self, executable);
    pub(crate) const EXTRACTED: u8 = 2;
    pub(crate) const FILE_NAME_OFFSET: usize = offset_of!(Self, file_name);
    /// Marks the start of a slot. A binary with artifacts has it nowhere else,
    /// as long as it doesn't use `extract`: `new` only runs at compile time.
    ///
    /// The name is there to recognize it in a hex dump. The 64 random bits after
    /// it tell it apart from other uses of the name. They aren't valid UTF-8, so
    /// no text contains them.
    pub const MAGIC: [u8; 21] = *b"fspy-artifact\x48\x65\xb9\xa7\xc0\x0c\x98\x5d";
    pub(crate) const NOT_EXTRACTED: u8 = 1;
    pub const SOURCE_CAPACITY: usize = 4096;
    pub const SOURCE_OFFSET: usize = offset_of!(Self, source);
    pub(crate) const STATE_OFFSET: usize = offset_of!(Self, state);

    /// A slot of a binary whose artifacts aren't extracted yet.
    ///
    /// # Panics
    ///
    /// Panics if `file_name` isn't a plain file name of at most 64 bytes, or
    /// `source` is longer than [`Slot::SOURCE_CAPACITY`]. It's called at
    /// compile time, so that's a compile error.
    // `inline` keeps the compiler from generating code for this function,
    // which would put `MAGIC` in the binary outside of a slot.
    #[inline]
    #[must_use]
    pub const fn new(file_name: &str, source: &str, executable: bool) -> Self {
        let mut i = 0;
        while i < file_name.len() {
            let byte = file_name.as_bytes()[i];
            assert!(byte != b'/' && byte != b'\\', "the artifact's file name is a path");
            i += 1;
        }
        assert!(!file_name.is_empty(), "the artifact's file name is empty");
        Self {
            magic: Self::MAGIC,
            state: Self::NOT_EXTRACTED,
            executable: executable as u8,
            file_name: zero_padded(file_name),
            source: zero_padded(source),
        }
    }

    /// The path of the file next to the binary.
    ///
    /// # Errors
    ///
    /// Returns an error if the artifacts weren't extracted from the binary, or
    /// the file isn't next to it, or isn't executable but should be.
    pub fn path(&'static self) -> io::Result<PathBuf> {
        // `extract` changes the slot in the built binary, which the compiler
        // doesn't know about: a plain read would be compiled into the value at
        // compile time. Reading all of it also keeps the compiler from
        // dropping the parts that nothing else reads.
        #[expect(
            clippy::volatile_composites,
            reason = "nothing writes to the slot at runtime, so it can be read in any number of \
                      accesses"
        )]
        // SAFETY: `self` is valid for reads, and `Slot` is only bytes.
        let slot = unsafe { ptr::read_volatile(self) };

        let binary = module_path(ptr::from_ref(self).cast())?;
        if slot.state != Self::EXTRACTED {
            return Err(io::Error::other(format!(
                "the artifacts of {} aren't extracted: run `fspy_extract_artifacts` on it after \
                 building it",
                binary.display()
            )));
        }
        let file_name = until_zero(&slot.file_name).map_err(io::Error::other)?;
        let path = binary.with_file_name(file_name);
        let metadata = fs::metadata(&path).map_err(|err| {
            io::Error::new(
                err.kind(),
                format!("{}, which {} needs: {err}", path.display(), binary.display()),
            )
        })?;
        #[cfg(unix)]
        if slot.executable != 0 {
            use std::os::unix::fs::PermissionsExt as _;
            if metadata.permissions().mode() & 0o111 == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!(
                        "{}, which {} runs, isn't executable",
                        path.display(),
                        binary.display()
                    ),
                ));
            }
        }
        #[cfg(not(unix))]
        let _ = metadata;
        Ok(path)
    }
}

#[inline]
const fn zero_padded<const N: usize>(value: &str) -> [u8; N] {
    assert!(value.len() <= N, "the artifact's file name or path is too long");
    let mut padded = [0; N];
    let mut i = 0;
    while i < value.len() {
        assert!(value.as_bytes()[i] != 0, "the artifact's file name or path has a NUL");
        padded[i] = value.as_bytes()[i];
        i += 1;
    }
    padded
}

/// The text of a zero-padded field.
pub fn until_zero(field: &[u8]) -> Result<&str, Utf8Error> {
    let len = field.iter().position(|&byte| byte == 0).unwrap_or(field.len());
    str::from_utf8(&field[..len])
}
