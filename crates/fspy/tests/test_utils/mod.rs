use std::{mem::discriminant, path::Path};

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
pub use vt_subprocess_test::command_for_fn;

/// Whether fspy tracked `path` as `expected`.
///
/// On Windows, fspy reports verbatim paths, so `expected` is put in verbatim
/// form too, unless it already is, as `canonicalize` returns it. Paths the
/// traced process named in plain Win32 form, such as files it opened relative
/// to a directory handle, are reported as they are, so the plain form of
/// `expected` matches too.
fn is_path(path: &fspy::Path, expected: &Path) -> bool {
    let path = path.to_path();
    #[cfg(windows)]
    {
        let verbatim = omnipath::windows::WinPathExt::to_verbatim(expected)
            .expect("expected paths can be made verbatim");
        let plain = verbatim.to_str().and_then(|verbatim| verbatim.strip_prefix(r"\\?\"));
        path == verbatim || plain.is_some_and(|plain| path == Path::new(plain))
    }
    #[cfg(not(windows))]
    {
        path == expected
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
                path_accesses.push((access, expected(path)));
            }
        }
    }

    if path_accesses.iter().any(|(access, _)| matches!(access, PathAccess::ReadDir(_))) {
        // ReadDir already implies Read.
        path_accesses.retain(|(access, _)| !matches!(access, PathAccess::Read(_)));
    }

    assert!(
        !path_accesses.is_empty()
            && path_accesses
                .iter()
                .all(|(access, expected)| discriminant(access) == discriminant(expected)),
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
        access.paths().any(|path| {
            discriminant(&access) == discriminant(&expected(path)) && is_path(path, expected_path)
        })
    });
    assert!(
        found,
        "Expected an access to {} of the expected kind. All accesses: {:?}",
        expected_path.display(),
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

    use fspy_shared_unix::is_dynamically_linked_to_libc;

    const TEST_BIN_CONTENT: &[u8] = include_bytes!(env!("CARGO_BIN_FILE_FSPY_TEST_BIN"));

    static TEST_BIN_PATH: LazyLock<PathBuf> = LazyLock::new(|| {
        assert_eq!(
            is_dynamically_linked_to_libc(TEST_BIN_CONTENT),
            Ok(false),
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
