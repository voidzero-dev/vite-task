mod test_utils;

use std::{env::vars_os, ffi::OsString};

use fspy::{PathAccess, PathAccessIterable};
use test_log::test;

/// Get the packages/tools/.bin directory path
fn tools_bin_dir() -> std::path::PathBuf {
    // Resolve CARGO_MANIFEST_DIR at run time, not via `env!`: a compile-time
    // path can point at a different checkout than the one executing the test.
    let manifest_dir = std::path::PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").unwrap());
    manifest_dir
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("packages")
        .join("tools")
        .join("node_modules")
        .join(".bin")
}

/// Find the oxlint executable in packages/tools
fn find_oxlint() -> std::path::PathBuf {
    let tools_dir = tools_bin_dir();
    which::which_in("oxlint", Some(&tools_dir), std::env::current_dir().unwrap())
        .expect("oxlint not found in packages/tools/node_modules/.bin")
}

async fn track_oxlint(dir: &std::path::Path, args: &[&str]) -> anyhow::Result<PathAccessIterable> {
    let oxlint_path = find_oxlint();
    let mut command = fspy::Command::new(&oxlint_path);

    // Build PATH with packages/tools/.bin prepended so oxlint can find tsgolint
    let tools_dir = tools_bin_dir();
    let new_path = if let Some(existing_path) = std::env::var_os("PATH") {
        let mut paths = vec![tools_dir.as_os_str().to_owned()];
        paths.extend(std::env::split_paths(&existing_path).map(std::path::PathBuf::into_os_string));
        std::env::join_paths(paths)?
    } else {
        OsString::from(&tools_dir)
    };

    command.args(args).envs(vars_os()).env("PATH", new_path).current_dir(dir);

    let (mut child, tracker) = command.spawn()?;
    // oxlint may return non-zero if it finds lint errors, that's OK
    child.wait().await?;
    Ok(tracker.finish()?)
}

#[test(tokio::test)]
#[ignore = "requires `pnpm install` (workspace root)"]
async fn oxlint_reads_js_file() -> anyhow::Result<()> {
    let tmpdir = tempfile::tempdir()?;
    // on macOS, tmpdir.path() may be a symlink, so we need to canonicalize it
    let tmpdir_path = std::fs::canonicalize(tmpdir.path())?;

    let js_file = tmpdir_path.join("test.js");
    std::fs::write(&js_file, "console.log('hello');")?;

    let accesses = track_oxlint(&tmpdir_path, &[]).await?;

    // Check that oxlint read the JS file
    test_utils::assert_contains(&accesses, &js_file, PathAccess::Read);

    Ok(())
}

#[test(tokio::test)]
#[ignore = "requires `pnpm install` (workspace root)"]
async fn oxlint_reads_directory() -> anyhow::Result<()> {
    let tmpdir = tempfile::tempdir()?;

    // on macOS, tmpdir.path() may be a symlink, so we need to canonicalize it
    let tmpdir_path = std::fs::canonicalize(tmpdir.path())?;

    let accesses = track_oxlint(&tmpdir_path, &[]).await?;

    // Check that oxlint read the directory to find JS files
    // This is the key check - if READ_DIR is not tracked, cache won't detect new files
    test_utils::assert_contains(&accesses, &tmpdir_path, test_utils::read_dir);
    Ok(())
}

// Skipped on musl: type-aware linting needs `oxlint-tsgolint`, which has no
// musl build. Since 7.1.2000 its linux-x64 binary needs glibc's dynamic
// loader: https://github.com/oxc-project/tsgolint/issues/1625
#[cfg(not(target_env = "musl"))]
#[test(tokio::test)]
#[ignore = "requires `pnpm install` (workspace root)"]
async fn oxlint_type_aware() -> anyhow::Result<()> {
    let tmpdir = tempfile::tempdir()?;
    // on macOS, tmpdir.path() may be a symlink, so we need to canonicalize it
    let tmpdir_path = std::fs::canonicalize(tmpdir.path())?;

    // Create a simple TypeScript file
    let ts_file = tmpdir_path.join("index.ts");
    std::fs::write(
        &ts_file,
        r"
import type { Foo } from './types';
declare const _foo: Foo;
",
    )?;

    // Run oxlint without --type-aware first
    let accesses = track_oxlint(&tmpdir_path, &[""]).await?;
    let access_to_types_ts = accesses.iter().find(|access| {
        access.paths().any(|path| {
            path.to_path().strip_prefix(&tmpdir_path).is_ok_and(|p| p.ends_with("types.ts"))
        })
    });
    assert_eq!(access_to_types_ts, None, "oxlint should not read types.ts without --type-aware");

    // Run oxlint with --type-aware to enable type-aware linting
    let accesses = track_oxlint(&tmpdir_path, &["--type-aware"]).await?;

    // Check that oxlint read types.ts
    test_utils::assert_contains(&accesses, &tmpdir_path.join("types.ts"), PathAccess::Read);

    Ok(())
}
