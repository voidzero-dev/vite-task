//! Internal to [`fspy`](https://docs.rs/fspy). Its API can change in any
//! release, so don't use it directly. Only depend on it to turn on its
//! `sidecar` feature, as its README describes.
#![doc(hidden)]

use std::{io, path::PathBuf};

mod embedded;
pub mod extract;
#[cfg(target_os = "linux")]
mod linux;
mod module_path;
mod sidecar;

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
pub struct Artifact(Source);

#[derive(Clone, Copy)]
enum Source {
    Embedded(Embedded),
    Sidecar(&'static Slot),
}

impl Artifact {
    #[must_use]
    pub const fn embedded(
        file_name: &'static str,
        content: &'static [u8],
        hash: Option<&'static str>,
        executable: bool,
    ) -> Self {
        Self(Source::Embedded(Embedded { file_name, content, hash, executable }))
    }

    #[must_use]
    pub const fn sidecar(slot: &'static Slot) -> Self {
        Self(Source::Sidecar(slot))
    }

    /// The path of the file on disk.
    ///
    /// An embedded artifact is written, if it isn't there yet, to the current
    /// user's own folder in the system temp dir, whose name starts with
    /// `temp_dir_prefix`.
    ///
    /// # Errors
    ///
    /// - Embedded: the folder or the file can't be written, or, on Unix, the
    ///   existing folder isn't one that only the current user can write to.
    /// - Sidecar: the artifacts weren't extracted from the binary, or the file
    ///   isn't next to it, or isn't executable but should be.
    pub fn path(&self, temp_dir_prefix: &str) -> io::Result<PathBuf> {
        match &self.0 {
            Source::Embedded(embedded) => embedded.write_in_user_temp_dir(temp_dir_prefix),
            Source::Sidecar(slot) => slot.path(),
        }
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
#[cfg(not(feature = "sidecar"))]
#[macro_export]
macro_rules! artifact {
    ($($args:tt)*) => { $crate::embedded_artifact!($($args)*) };
}

/// See the definition without the `sidecar` feature.
#[doc(hidden)]
#[cfg(feature = "sidecar")]
#[macro_export]
macro_rules! artifact {
    ($($args:tt)*) => { $crate::sidecar_artifact!($($args)*) };
}

/// [`artifact!`] without the `sidecar` feature.
#[doc(hidden)]
#[macro_export]
macro_rules! embedded_artifact {
    ($file_name:literal, $env_var:literal $(,)?) => {
        $crate::embedded_artifact!(@ $file_name, $env_var, false)
    };
    ($file_name:literal, $env_var:literal, executable $(,)?) => {
        $crate::embedded_artifact!(@ $file_name, $env_var, true)
    };
    (@ $file_name:literal, $env_var:literal, $executable:literal) => {
        $crate::Artifact::embedded(
            $file_name,
            ::core::include_bytes!($crate::artifact_file!($env_var)),
            ::core::option_env!(::core::concat!($env_var, "_HASH")),
            $executable,
        )
    };
}

/// [`artifact!`] with the `sidecar` feature.
#[doc(hidden)]
#[macro_export]
macro_rules! sidecar_artifact {
    ($file_name:literal, $env_var:literal $(,)?) => {
        $crate::sidecar_artifact!(@ $file_name, $env_var, false)
    };
    ($file_name:literal, $env_var:literal, executable $(,)?) => {
        $crate::sidecar_artifact!(@ $file_name, $env_var, true)
    };
    (@ $file_name:literal, $env_var:literal, $executable:literal) => {{
        static SLOT: $crate::Slot =
            $crate::Slot::new($file_name, $crate::artifact_file!($env_var), $executable);
        $crate::Artifact::sidecar(&SLOT)
    }};
}

/// The path that `$env_var` holds at compile time.
#[doc(hidden)]
#[macro_export]
macro_rules! artifact_file {
    ($env_var:literal) => {
        ::core::env!(
            $env_var,
            "declare the artifact as a Cargo artifact dependency under `[dependencies]`, \
             or publish its path from a build script via `cargo:rustc-env`"
        )
    };
}
