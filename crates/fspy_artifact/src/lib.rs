//! Internal to [`fspy`](https://docs.rs/fspy). Its API can change in any
//! release, so don't use it directly. To ship its files next to the binary, turn
//! on `fspy`'s `sidecar-artifacts` feature, as the README of this crate describes.
#![doc(hidden)]

use std::{io, path::PathBuf};

#[cfg(not(feature = "sidecar"))]
mod embedded;
pub mod extract;
#[cfg(all(target_os = "linux", not(feature = "sidecar")))]
mod linux;
mod module_path;
mod sidecar;

#[cfg(not(feature = "sidecar"))]
use embedded::Embedded;
pub use sidecar::Slot;

/// A file that the binary needs on disk at runtime.
///
/// Some APIs take a path — `LoadLibrary` and `DYLD_INSERT_LIBRARIES` — and
/// helper binaries have to exist as actual files to be spawned. Construct one
/// with [`artifact!`], and get its path with [`Artifact::path`]. The crate's
/// `sidecar` feature picks where the file comes from:
///
/// - Without it, the content is embedded into the binary, which stays a single
///   file, and written to the system temp dir when first needed.
/// - With it, the file is next to the binary, and isn't written at runtime.
///   The binary only has the path that the file had when it was
///   compiled. After building it, run `fspy_extract_artifacts` on it, which
///   copies the files next to it and removes those paths (see [`extract`]).
#[derive(Clone, Copy)]
pub struct Artifact(
    #[cfg(not(feature = "sidecar"))] Embedded,
    #[cfg(feature = "sidecar")] &'static Slot,
);

impl Artifact {
    #[cfg(not(feature = "sidecar"))]
    #[must_use]
    pub const fn __new(
        file_name: &'static str,
        content: &'static [u8],
        hash: Option<&'static str>,
        executable: bool,
    ) -> Self {
        Self(Embedded { file_name, content, hash, executable })
    }

    #[cfg(feature = "sidecar")]
    #[must_use]
    pub const fn __new(slot: &'static Slot) -> Self {
        Self(slot)
    }

    /// The path of the file on disk.
    ///
    /// Without the `sidecar` feature, the file is written, if it isn't there
    /// yet, to the current user's own folder in the system temp dir, whose name
    /// starts with `temp_dir_prefix`.
    ///
    /// # Errors
    ///
    /// - Without the `sidecar` feature: the folder or the file can't be written,
    ///   or, on Unix, the existing folder isn't one that only the current user
    ///   can write to.
    /// - With it: see [`Slot::path`].
    #[cfg_attr(
        feature = "sidecar",
        expect(unused_variables, reason = "nothing is written to the temp dir")
    )]
    pub fn path(self, temp_dir_prefix: &str) -> io::Result<PathBuf> {
        #[cfg(not(feature = "sidecar"))]
        return self.0.write_in_user_temp_dir(temp_dir_prefix);
        #[cfg(feature = "sidecar")]
        return self.0.path();
    }
}

/// Construct an [`Artifact`] from an env var holding a file path at compile
/// time.
///
/// Usage: `artifact!("fspy_preload.dylib", "CARGO_CDYLIB_FILE_FSPY_PRELOAD_MACOS")`
/// where the first argument is the file name the artifact gets on disk (with a
/// hash added when it's written to the temp dir) and the second is the env var
/// holding the file's absolute path: a Cargo artifact dependency's
/// `CARGO_<KIND>_FILE_<DEP>`, or a var the consuming crate's build script
/// published via `cargo:rustc-env`. Add `executable` as the third argument for
/// a file that's spawned.
///
/// If the env var with `_HASH` appended is set too, its value is a hash of
/// the file's content, which names an embedded artifact's file instead of one
/// computed at runtime. A build script that already knows a hash of a file it
/// publishes can publish that too; it must differ for different content, and
/// be valid in a filename. Cargo sets no such var for artifact dependencies,
/// so their xxh3-128 is computed when they're written.
// The crate's `doc(hidden)` doesn't cover exported macros.
#[doc(hidden)]
#[macro_export]
macro_rules! artifact {
    ($file_name:literal, $env_var:literal $(,)?) => {
        $crate::__artifact!($file_name, $env_var, false)
    };
    ($file_name:literal, $env_var:literal, executable $(,)?) => {
        $crate::__artifact!($file_name, $env_var, true)
    };
}

/// The part of [`artifact!`] that depends on the `sidecar` feature. The feature
/// is checked here, not in the crate that uses the macro.
#[doc(hidden)]
#[cfg(not(feature = "sidecar"))]
#[macro_export]
macro_rules! __artifact {
    ($file_name:literal, $env_var:literal, $executable:literal) => {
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

/// See the definition without the `sidecar` feature.
#[doc(hidden)]
#[cfg(feature = "sidecar")]
#[macro_export]
macro_rules! __artifact {
    ($file_name:literal, $env_var:literal, $executable:literal) => {{
        static SLOT: $crate::Slot = $crate::Slot::new(
            $file_name,
            ::core::env!(
                $env_var,
                "declare the artifact as a Cargo artifact dependency under `[dependencies]`, \
                 or publish its path from a build script via `cargo:rustc-env`"
            ),
            $executable,
        );
        $crate::Artifact::__new(&SLOT)
    }};
}
