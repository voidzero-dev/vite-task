use std::path::Path;

use fspy::{PathAccess, PathAccessIterable, TrackingIncomplete};
// Used by the track_child! macro; not all test files use this macro
#[doc(hidden)]
#[expect(
    clippy::useless_attribute,
    reason = "allow attribute on re-export required for macro usage"
)]
#[expect(
    clippy::allow_attributes,
    reason = "allow attribute on re-export required for macro usage"
)]
#[allow(
    unused_imports,
    reason = "used by track_child! macro; not all test files use this macro"
)]
pub use fspy_subprocess_test::command_for_fn;

/// `path` as fspy reports it: on Windows, in verbatim form, unless it already
/// is, as `canonicalize` returns it.
///
/// # Panics
///
/// Panics if the path can't be made verbatim.
#[cfg_attr(not(windows), expect(clippy::missing_const_for_fn, reason = "not const on Windows"))]
pub fn reported_path(path: &Path) -> std::borrow::Cow<'_, Path> {
    #[cfg(windows)]
    return std::borrow::Cow::Owned(
        omnipath::windows::WinPathExt::to_verbatim(path)
            .expect("expected paths can be made verbatim"),
    );
    #[cfg(not(windows))]
    std::borrow::Cow::Borrowed(path)
}

/// Whether fspy tracked `path` as `expected`.
fn is_path(path: &fspy::Path, expected: &Path) -> bool {
    path.to_path() == reported_path(expected)
}

/// The expected access of a listed folder. When the folder last changed isn't
/// compared.
#[expect(
    clippy::allow_attributes,
    reason = "allow attribute required for conditionally-used helper"
)]
#[allow(dead_code, reason = "not all test files use this helper")]
pub const fn read_dir(path: &fspy::Path) -> PathAccess<'_> {
    PathAccess::ReadDir { path, changed: None }
}

/// `access`, without when a listed folder last changed.
const fn without_change(access: PathAccess<'_>) -> PathAccess<'_> {
    match access {
        PathAccess::ReadDir { path, changed: _ } => read_dir(path),
        access => access,
    }
}

/// Asserts that `expected_path` was accessed, and only as `expected` (a
/// variant such as `PathAccess::Read`).
///
/// # Panics
///
/// Panics if the path was not accessed, or was accessed in another way.
#[expect(
    clippy::allow_attributes,
    reason = "allow attribute required for conditionally-used helper"
)]
#[allow(dead_code, reason = "not all test files use this helper")]
#[track_caller]
pub fn assert_contains<'a>(
    accesses: &'a PathAccessIterable,
    expected_path: &Path,
    expected: fn(&'a fspy::Path) -> PathAccess<'a>,
) {
    // Each access to the path, paired with what it was expected to be.
    let mut path_accesses = Vec::new();
    for access in accesses.iter() {
        for path in access.paths() {
            if is_path(path, expected_path) {
                path_accesses.push((without_change(access), expected(path)));
            }
        }
    }

    if path_accesses.iter().any(|(access, _)| matches!(access, PathAccess::ReadDir { .. })) {
        // ReadDir already implies Read.
        path_accesses.retain(|(access, _)| !matches!(access, PathAccess::Read(_)));
    }

    assert!(
        !path_accesses.is_empty()
            && path_accesses.iter().all(|(access, expected)| access == expected),
        "Expected accesses to {} to match, as (actual, expected): {:?}. All accesses: {:?}",
        expected_path.display(),
        path_accesses,
        accesses.iter().collect::<Vec<_>>()
    );
}

/// Asserts that `expected_path` was accessed as `expected` (a variant such as
/// `PathAccess::Write`), whatever other accesses to it there were.
///
/// # Panics
///
/// Panics if the path was not accessed as `expected`.
#[expect(
    clippy::allow_attributes,
    reason = "allow attribute required for conditionally-used helper"
)]
#[allow(dead_code, reason = "not all test files use this helper")]
#[track_caller]
pub fn assert_includes<'a>(
    accesses: &'a PathAccessIterable,
    expected_path: &Path,
    expected: fn(&'a fspy::Path) -> PathAccess<'a>,
) {
    let found = accesses.iter().any(|access| {
        access
            .paths()
            .any(|path| without_change(access) == expected(path) && is_path(path, expected_path))
    });
    assert!(
        found,
        "Expected an access to {} of the expected kind. All accesses: {:?}",
        expected_path.display(),
        accesses.iter().collect::<Vec<_>>()
    );
}

/// Asserts that `source` was moved to `target`, and that `target` was not
/// accessed in any other way.
///
/// # Panics
///
/// Panics if there was no such move, or if `target` was also accessed in
/// another way.
#[expect(
    clippy::allow_attributes,
    reason = "allow attribute required for conditionally-used helper"
)]
#[allow(dead_code, reason = "not all test files use this helper")]
#[track_caller]
pub fn assert_moved(accesses: &PathAccessIterable, source: &Path, target: &Path) {
    let target_accesses = accesses
        .iter()
        .filter(|access| access.paths().any(|path| is_path(path, target)))
        .collect::<Vec<_>>();
    assert!(
        !target_accesses.is_empty()
            && target_accesses.iter().all(|access| {
                matches!(access, PathAccess::Move { source: from, target: to }
                    if is_path(from, source) && is_path(to, target))
            }),
        "Expected {} to be accessed only by a move from {}, found: {:?}. All accesses: {:?}",
        target.display(),
        source.display(),
        target_accesses,
        accesses.iter().collect::<Vec<_>>()
    );
}

/// Asserts that `source` was copied to `target` in one call, whatever other
/// accesses to them there were.
///
/// # Panics
///
/// Panics if there was no such copy.
#[expect(
    clippy::allow_attributes,
    reason = "allow attribute required for conditionally-used helper"
)]
#[allow(dead_code, reason = "not all test files use this helper")]
#[track_caller]
pub fn assert_copied(accesses: &PathAccessIterable, source: &Path, target: &Path) {
    assert!(
        accesses.iter().any(|access| {
            matches!(access, PathAccess::Copy { source: from, target: to }
                if is_path(from, source) && is_path(to, target))
        }),
        "Expected a copy from {} to {}. All accesses: {:?}",
        source.display(),
        target.display(),
        accesses.iter().collect::<Vec<_>>()
    );
}

/// Asserts that `unexpected_path` was not accessed in any way.
///
/// # Panics
///
/// Panics if the path was accessed.
#[expect(
    clippy::allow_attributes,
    reason = "allow attribute required for conditionally-used helper"
)]
#[allow(dead_code, reason = "not all test files use this helper")]
#[track_caller]
pub fn assert_not_contains(accesses: &PathAccessIterable, unexpected_path: &Path) {
    let matching = accesses
        .iter()
        .filter(|access| access.paths().any(|path| is_path(path, unexpected_path)))
        .collect::<Vec<_>>();
    assert!(
        matching.is_empty(),
        "Expected no accesses to {}, found: {:?}",
        unexpected_path.display(),
        matching
    );
}

/// Spawns a subprocess that executes the given function with file access tracking.
///
/// - $arg: The argument to pass to the function
/// - $body: The function to run in the subprocess
///
/// Returns the tracked file accesses from the subprocess.
#[macro_export]
macro_rules! track_fn {
    ($arg: expr, $body: expr) => {{
        let cmd = $crate::test_utils::command_for_fn!($arg, $body);
        $crate::test_utils::track(fspy::Command::from(cmd))
    }};
}

/// Runs `command` with file access tracking until it exits, asserts that it
/// succeeded, and returns what fspy recorded.
///
/// # Panics
///
/// Panics if the command exits unsuccessfully.
#[expect(
    clippy::allow_attributes,
    reason = "allow attribute required for conditionally-used helper"
)]
#[allow(dead_code, reason = "not all test files use this helper")]
pub async fn run_tracked(
    command: fspy::Command,
) -> anyhow::Result<Result<PathAccessIterable, TrackingIncomplete>> {
    let (mut child, tracker) = command.spawn()?;
    let status = child.wait().await?;
    assert!(status.success(), "the tracked command failed: {status}");
    Ok(tracker.finish())
}

/// Like [`run_tracked`], for a run whose accesses must all be recorded.
///
/// # Panics
///
/// Panics if the command exits unsuccessfully.
#[expect(
    clippy::allow_attributes,
    reason = "allow attribute required for conditionally-used helper"
)]
#[allow(dead_code, reason = "used by track_fn! macro; not all test files use this helper")]
pub async fn track(command: fspy::Command) -> anyhow::Result<PathAccessIterable> {
    Ok(run_tracked(command).await??)
}

/// Writes the static test binary to a file named after the current test
/// binary, so test binaries running at once don't rewrite a file another one
/// is executing, and returns its path.
///
/// # Panics
///
/// Panics if the test binary is not statically linked or cannot be written.
#[cfg(all(target_os = "linux", not(target_env = "musl")))]
#[expect(
    clippy::allow_attributes,
    reason = "allow attribute required for conditionally-used helper"
)]
#[allow(dead_code, reason = "not all test files use this helper")]
pub fn test_bin_path() -> &'static Path {
    use std::{
        fs::{self, Permissions},
        os::unix::fs::PermissionsExt as _,
        path::PathBuf,
        sync::LazyLock,
    };

    use elf::{ElfBytes, abi::PT_INTERP, endian::AnyEndian};

    const TEST_BIN_CONTENT: &[u8] = include_bytes!(env!("CARGO_BIN_FILE_FSPY_TEST_BIN"));

    static TEST_BIN_PATH: LazyLock<PathBuf> = LazyLock::new(|| {
        let elf = ElfBytes::<AnyEndian>::minimal_parse(TEST_BIN_CONTENT)
            .expect("the test binary is not an ELF file");
        let segments = elf.segments().expect("the test binary has no program headers");
        assert!(
            segments.iter().all(|segment| segment.p_type != PT_INTERP),
            "Test binary is not a static executable"
        );

        let test_bin_path = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
            .join(concat!("fspy-test-bin-", env!("CARGO_CRATE_NAME")));
        fs::write(&test_bin_path, TEST_BIN_CONTENT).expect("failed to write test binary");
        fs::set_permissions(&test_bin_path, Permissions::from_mode(0o755))
            .expect("failed to set permissions on test binary");

        test_bin_path
    });
    TEST_BIN_PATH.as_path()
}
