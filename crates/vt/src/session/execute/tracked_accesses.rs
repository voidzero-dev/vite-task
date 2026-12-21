//! Normalize raw fspy path accesses into workspace-relative, filtered form.
//!
//! User-configured negative globs are NOT applied here. They are applied later,
//! separately for reads (input config) and writes (output config), since those
//! two configs are independent.
#![cfg(fspy)]

use std::mem::discriminant;

use fspy::{PathAccess, PathAccessIterable};
use rustc_hash::FxHashSet;
use vt_path::{AbsolutePath, RelativePath, RelativePathBuf};

use super::{fingerprint::PathRead, ignored_paths::is_ignored_workspace_path};
use crate::collections::HashMap;

/// Tracked file accesses from fspy, normalized to workspace-relative paths.
#[derive(Default, Debug)]
pub struct TrackedPathAccesses {
    /// Tracked path reads
    pub path_reads: HashMap<RelativePathBuf, PathRead>,

    /// Tracked path writes
    pub path_writes: FxHashSet<RelativePathBuf>,

    /// Tracked rename targets: the new paths of renamed files and folders,
    /// and of folders cloned on macOS
    pub rename_targets: FxHashSet<RelativePathBuf>,

    /// Tracked mkdirs: the folders the task made, or tried to make
    pub mkdirs: FxHashSet<RelativePathBuf>,
}

impl TrackedPathAccesses {
    /// Build from fspy's raw iterable by resolving `..` components and then
    /// stripping the workspace prefix, so paths outside the workspace are
    /// skipped. Built-in ignored paths (see [`super::ignored_paths`]),
    /// including `.git/*`, pnpm's workspace state files, Vite's `.vite-temp`,
    /// `.DS_Store`, and paths in the task cache at `cache_root`, are skipped
    /// too.
    /// User-configured negatives are applied by the caller (see module docs).
    ///
    /// # Panics
    ///
    /// Panics on Windows if `workspace_root` cannot be converted to a verbatim
    /// path.
    pub fn from_raw(
        raw: &PathAccessIterable,
        workspace_root: &AbsolutePath,
        cache_root: Option<&RelativePath>,
    ) -> Self {
        // fspy reports verbatim paths on Windows.
        let workspace_root =
            workspace_root.to_verbatim().expect("workspace root has a verbatim path");
        // Programs access the same paths over and over. A repeated access
        // changes nothing, so it's skipped before its path is worked out.
        let mut seen = FxHashSet::default();

        let mut accesses = Self::default();
        for access in raw.iter() {
            let (PathAccess::Read(path)
            | PathAccess::Write(path)
            | PathAccess::ReadWrite(path)
            | PathAccess::ReadDir(path)
            | PathAccess::RenameTarget(path)
            | PathAccess::Mkdir(path)) = access;
            if !seen.insert((discriminant(&access), path)) {
                continue;
            }
            let Some(path) = tracked_workspace_path(&path.to_path(), &workspace_root, cache_root)
            else {
                continue;
            };
            match access {
                PathAccess::Read(_) => {
                    accesses.add_read(path);
                }
                PathAccess::Write(_) => {
                    accesses.path_writes.insert(path);
                }
                PathAccess::ReadWrite(_) => {
                    accesses.add_read(path.clone());
                    accesses.path_writes.insert(path);
                }
                PathAccess::ReadDir(_) => {
                    accesses.add_read(path).read_dir_entries = true;
                }
                PathAccess::RenameTarget(_) => {
                    accesses.rename_targets.insert(path);
                }
                PathAccess::Mkdir(_) => {
                    accesses.mkdirs.insert(path);
                }
            }
        }
        accesses
    }

    fn add_read(&mut self, path: RelativePathBuf) -> &mut PathRead {
        self.path_reads.entry(path).or_insert(PathRead { read_dir_entries: false })
    }
}

/// The workspace-relative path of the tracked `path`, or `None` if it's
/// outside the workspace or skipped (see [`normalize_tracked_workspace_path`]).
///
/// `workspace_root` must be in verbatim form on Windows, like `path`.
#[expect(clippy::disallowed_types, reason = "fspy reports tracked paths as std::path::Path")]
fn tracked_workspace_path(
    path: &std::path::Path,
    workspace_root: &AbsolutePath,
    cache_root: Option<&RelativePath>,
) -> Option<RelativePathBuf> {
    // Resolve `..` components before stripping the workspace root. fspy may
    // report paths like `<workspace>/packages/sub-pkg/../shared/dist/output.js`,
    // which is `packages/shared/dist/output.js`, and on Unix reports a relative
    // open of `../site/index.html` from the workspace root as
    // `<workspace>/../site/index.html`, which is outside the workspace. On
    // Windows, malformed paths like `c:\workspace\subdir\c:\workspace\subdir`
    // don't stay absolute when cleaned, so they're skipped. Paths rarely need
    // cleaning, so they're cleaned only when they do, saving a copy of every
    // other path.
    let path = AbsolutePath::new(path)?;
    let cleaned;
    let path = if path.is_clean() {
        path
    } else {
        cleaned = path.clean()?;
        &cleaned
    };
    let stripped_path = path.as_path().strip_prefix(workspace_root.as_path()).ok()?;
    normalize_tracked_workspace_path(stripped_path, cache_root)
}

#[expect(
    clippy::disallowed_types,
    reason = "std::path::Path::strip_prefix returns std::path::Path; convert to RelativePathBuf immediately"
)]
fn normalize_tracked_workspace_path(
    stripped_path: &std::path::Path,
    cache_root: Option<&RelativePath>,
) -> Option<RelativePathBuf> {
    // Ignore paths that aren't portable, like ones with non-UTF-8 names.
    let relative = RelativePathBuf::new(stripped_path).ok()?;

    if is_ignored_workspace_path(&relative, cache_root) {
        return None;
    }

    Some(relative)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The workspace-relative path of `path` under the workspace root `/repo`
    /// (`C:\repo` on Windows), tracked as fspy reports it: joined to the root,
    /// `..` included, and verbatim on Windows.
    fn tracked(path: &str) -> Option<RelativePathBuf> {
        let workspace_root = AbsolutePath::new(if cfg!(windows) { r"C:\repo" } else { "/repo" })
            .unwrap()
            .to_verbatim()
            .unwrap();
        let path = workspace_root.join(path);
        tracked_workspace_path(path.as_path(), &workspace_root, None)
    }

    /// The workspace-relative path of `path`, a verbatim path as fspy reports
    /// it on Windows, under `workspace_root`.
    #[cfg(windows)]
    fn tracked_verbatim(workspace_root: &str, path: &str) -> Option<RelativePathBuf> {
        let workspace_root = AbsolutePath::new(workspace_root).unwrap().to_verbatim().unwrap();
        #[expect(
            clippy::disallowed_types,
            reason = "fspy reports tracked paths as std::path::Path"
        )]
        let path = std::path::Path::new(path);
        tracked_workspace_path(path, &workspace_root, None)
    }

    #[cfg(windows)]
    #[test]
    fn verbatim_paths_match_every_workspace_root_form() {
        let cases: [(&[&str], &str); 4] = [
            (&[r"C:\repo", r"\\?\C:\repo"], r"\\?\C:\repo\a.txt"),
            (&[r"C:\", r"\\?\C:\"], r"\\?\C:\a.txt"),
            (
                &[r"\\server\share\repo", r"\\?\UNC\server\share\repo"],
                r"\\?\UNC\server\share\repo\a.txt",
            ),
            (
                &[
                    r"\\server\share",
                    r"\\server\share\",
                    r"\\?\UNC\server\share",
                    r"\\?\UNC\server\share\",
                ],
                r"\\?\UNC\server\share\a.txt",
            ),
        ];
        for (roots, path) in cases {
            for &root in roots {
                assert_eq!(
                    tracked_verbatim(root, path),
                    Some(RelativePathBuf::new("a.txt").unwrap()),
                    "{path} under {root}"
                );
            }
        }
    }

    #[test]
    fn dot_dot_is_resolved_before_the_workspace_root_is_stripped() {
        let rel = |path: &str| Some(RelativePathBuf::new(path).unwrap());
        assert_eq!(
            tracked("packages/sub-pkg/../shared/dist/output.js"),
            rel("packages/shared/dist/output.js")
        );
        assert_eq!(tracked("../repo/dist/output.js"), rel("dist/output.js"));
        // A relative open of `../site/index.html` from the workspace root.
        assert_eq!(tracked("../site/index.html"), None);
        assert_eq!(tracked(".."), None);
    }

    /// `..` is a parent-directory component in verbatim paths too, so it's
    /// resolved in what fspy reports.
    #[cfg(windows)]
    #[test]
    fn dot_dot_is_resolved_in_verbatim_paths() {
        let rel = |path: &str| Some(RelativePathBuf::new(path).unwrap());
        for root in [r"C:\repo", r"\\?\C:\repo"] {
            assert_eq!(tracked_verbatim(root, r"\\?\C:\repo\..\outside\a.txt"), None);
            assert_eq!(tracked_verbatim(root, r"\\?\C:\repo\.."), None);
            assert_eq!(tracked_verbatim(root, r"\\?\C:\repo\sub\..\a.txt"), rel("a.txt"));
        }
    }

    #[test]
    fn pnpm_workspace_state_is_ignored() {
        #[expect(
            clippy::disallowed_types,
            reason = "normalize_tracked_workspace_path takes the std::path::Path that strip_prefix returns"
        )]
        let normalize =
            |path: &str| normalize_tracked_workspace_path(std::path::Path::new(path), None);
        assert!(normalize("node_modules/.pnpm-workspace-state-v1.json").is_none());
        assert!(normalize("node_modules/.pnpm-workspace-state-v2.json").is_none());
        assert!(normalize("packages/a/node_modules/.pnpm-workspace-state-v1.json").is_none());
        assert!(normalize("node_modules/.modules.yaml").is_some());
        assert!(normalize(".pnpm-workspace-state-v1.json").is_some());
        assert!(normalize("node_modules/a/.pnpm-workspace-state-v1.json").is_some());
    }

    #[test]
    fn vite_temp_is_ignored() {
        #[expect(
            clippy::disallowed_types,
            reason = "normalize_tracked_workspace_path takes the std::path::Path that strip_prefix returns"
        )]
        let normalize =
            |path: &str| normalize_tracked_workspace_path(std::path::Path::new(path), None);
        assert!(normalize("node_modules/.vite-temp").is_none());
        assert!(normalize("node_modules/.vite-temp/vite.config.ts.timestamp-1.mjs").is_none());
        assert!(normalize("packages/void/node_modules/.vite-temp").is_none());
        assert!(normalize("packages/void/node_modules/.vite-temp/sub/config.mjs").is_none());
        assert!(normalize(".vite-temp/config.mjs").is_some());
        assert!(normalize("node_modules/.vite-temp-other").is_some());
    }

    #[test]
    fn task_cache_is_ignored() {
        let cache_root = RelativePathBuf::new("node_modules/.vite/task-cache").unwrap();
        #[expect(
            clippy::disallowed_types,
            reason = "normalize_tracked_workspace_path takes the std::path::Path that strip_prefix returns"
        )]
        let normalize = |path: &str| {
            normalize_tracked_workspace_path(std::path::Path::new(path), Some(&cache_root))
        };
        assert!(normalize("node_modules/.vite/task-cache").is_none());
        assert!(normalize("node_modules/.vite/task-cache/v21/cache.db").is_none());
        assert!(normalize("node_modules/.vite").is_some());
        assert!(normalize("node_modules/.vite/task-cache-old/cache.db").is_some());
        assert!(normalize("node_modules/.vite/deps/react.js").is_some());
    }

    #[cfg(windows)]
    #[test]
    fn malformed_windows_drive_path_after_workspace_strip_is_ignored() {
        assert!(tracked(r"foo\C:\bar").is_none());
    }
}
