//! Internal to [`fspy`](https://docs.rs/fspy). Its API can change in any
//! release, so don't depend on it directly.
#![doc(hidden)]

use std::{io, path::PathBuf};

mod embedded;
#[cfg(target_os = "linux")]
mod linux;

use embedded::Embedded;

/// A file that the binary needs on disk at runtime.
///
/// Some APIs take a path — `LoadLibrary` and `DYLD_INSERT_LIBRARIES` — and
/// helper binaries have to exist as actual files to be spawned, but we want to
/// ship a single executable. So the content is embedded into the binary, like
/// with `include_bytes!`, and written to disk when first needed. Construct one
/// with [`artifact!`], and get its path with [`Artifact::path`].
///
/// Code that uses an artifact only names the file and asks for its path. How
/// the file gets on disk is up to this crate.
#[derive(Clone, Copy)]
pub struct Artifact(Embedded);

impl Artifact {
    #[doc(hidden)]
    #[must_use]
    pub const fn __new(
        file_name: &'static str,
        content: &'static [u8],
        hash: Option<&'static str>,
        executable: bool,
    ) -> Self {
        Self(Embedded { file_name, content, hash, executable })
    }

    /// The path of the file on disk.
    ///
    /// The file is written, if it isn't there yet, to the current user's own
    /// folder in the system temp dir, whose name starts with `temp_dir_prefix`.
    ///
    /// # Errors
    ///
    /// Returns an error if the folder or the file can't be written, or, on
    /// Unix, if the existing folder isn't one that only the current user can
    /// write to.
    pub fn path(&self, temp_dir_prefix: &str) -> io::Result<PathBuf> {
        self.0.write_in_user_temp_dir(temp_dir_prefix)
    }
}

/// Construct an [`Artifact`] from an env var holding a file path at compile
/// time.
///
/// Usage: `artifact!("fspy_preload.dylib", "CARGO_CDYLIB_FILE_FSPY_PRELOAD_MACOS")`
/// where the first argument is the file name the artifact gets on disk, with a
/// hash added, and the second is the env var holding the file's path: a Cargo
/// artifact dependency's `CARGO_<KIND>_FILE_<DEP>`, or a var the consuming
/// crate's build script published via `cargo:rustc-env`. Add `executable` as
/// the third argument for a file that's spawned.
///
/// If the env var with `_HASH` appended is set too, its value is a hash of
/// the file's content, which names the file on disk instead of one computed at
/// runtime. A build script that already knows a hash of a file it publishes can
/// publish that too; it must differ for different content, and be valid in a
/// filename. Cargo sets no such var for artifact dependencies, so their
/// xxh3-128 is computed when they're written.
// The crate's `doc(hidden)` doesn't cover exported macros.
#[doc(hidden)]
#[macro_export]
macro_rules! artifact {
    ($file_name:literal, $env_var:literal $(,)?) => {
        $crate::artifact!(@ $file_name, $env_var, false)
    };
    ($file_name:literal, $env_var:literal, executable $(,)?) => {
        $crate::artifact!(@ $file_name, $env_var, true)
    };
    (@ $file_name:literal, $env_var:literal, $executable:literal) => {
        $crate::Artifact::__new(
            $file_name,
            ::core::include_bytes!(::core::env!(
                $env_var,
                "declare the artifact as a Cargo artifact dependency under `[dependencies]`, \
                 or publish its path from a build script via `cargo:rustc-env`"
            )),
            ::core::option_env!(::core::concat!($env_var, "_HASH")),
            $executable,
        )
    };
}
