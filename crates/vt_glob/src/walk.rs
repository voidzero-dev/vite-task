//! Walking a folder for the files that path globs select.
//!
//! [`PathGlobWalk`] yields each file and symlink under a root whose path from
//! the root matches an include pattern and no exclude pattern. Backed by
//! `globstar-walk`, which starts at each include pattern's literal head and
//! skips folders no include pattern can reach.
//!
//! Patterns are read as `globstar-walk` reads them. Unlike in [`crate::path`],
//! an empty, `.` or `..` component is resolved: `./src/*` is `src/*`,
//! `a/../b/*` is `b/*` and `src/` is `src/**`. An include pattern's leading
//! `!`s cancel in pairs, and one left over makes it exclude. A leading `/`, a
//! `..` above the root or after a wildcard, or an exclude pattern that starts
//! with `!` makes the pattern an error.
//!
//! An exclude pattern leaves out the paths it matches, not what is below them:
//! `src/.hidden` keeps `src/.hidden/a.ts`. A folder whose whole content an
//! exclude pattern matches, as `dist/**` does for `dist`, is skipped unread.
//!
//! Symlinks are not followed: a link is yielded as itself and matched as a
//! file, so the exclude pattern `dist/**` keeps a link named `dist`, and `dist`
//! leaves it out. A path a pattern spells out is the exception: the walk for
//! `dist/**` reads through a link at `dist`, and a literal path names what it
//! links to.

use std::{fs, io};

use globstar_walk::{Walk, WalkError as WalkerError, WalkOptions};
use vt_path::{AbsolutePath, AbsolutePathBuf};
use vt_str::Str;

use crate::path::PathGlobError;

/// An entry a [`PathGlobWalk`] yielded.
#[derive(Debug)]
pub struct WalkEntry {
    /// The entry's absolute path, under the walk's root.
    pub path: AbsolutePathBuf,
    /// The entry's path from the root, `/`-separated: the text the patterns
    /// matched.
    pub relative: Str,
    /// A file or a symlink. Symlinks are not followed, except at a pattern's
    /// literal head.
    pub file_type: fs::FileType,
}

/// A folder or an entry a [`PathGlobWalk`] could not read.
#[derive(Debug, thiserror::Error)]
#[error("failed to read {}", .path.as_absolute_path())]
pub struct WalkError {
    path: AbsolutePathBuf,
    #[source]
    source: io::Error,
}

impl WalkError {
    #[must_use]
    pub fn kind(&self) -> io::ErrorKind {
        self.source.kind()
    }
}

/// The files and symlinks under a root that glob patterns select, each once,
/// in no particular order.
#[derive(Debug)]
pub struct PathGlobWalk {
    walk: Walk,
    root: Option<AbsolutePathBuf>,
}

impl PathGlobWalk {
    /// A walk of `root` for the files and symlinks matching any of `include`
    /// and none of `exclude`, both relative to `root`.
    ///
    /// # Errors
    /// Returns an error if any glob pattern is invalid.
    pub fn new<'p>(
        root: &AbsolutePath,
        include: impl IntoIterator<Item = &'p str>,
        exclude: impl IntoIterator<Item = &'p str>,
    ) -> Result<Self, PathGlobError> {
        let options = WalkOptions {
            dot: true,
            follow_symlinks: false,
            ignore: exclude.into_iter().map(str::to_owned).collect(),
            ..WalkOptions::new(root.as_path())
        };
        let walk = Walk::from_patterns(include, options).map_err(|error| match error {
            WalkerError::InvalidPattern { pattern, reason, .. } => {
                PathGlobError { pattern: Str::from(pattern), source: reason.into() }
            }
            error => unreachable!("{error}"),
        })?;
        let root = (walk.cwd() != root.as_path()).then(|| root.to_absolute_path_buf());
        Ok(Self { walk, root })
    }
}

const UNDER_ROOT: &str = "the walk reports paths under its absolute root";

impl Iterator for PathGlobWalk {
    type Item = Result<WalkEntry, WalkError>;

    fn next(&mut self) -> Option<Self::Item> {
        let entry = match self.walk.next()? {
            Ok(entry) => entry,
            Err(WalkerError::Io { path, source }) => {
                let path = AbsolutePathBuf::new(path).expect(UNDER_ROOT);
                return Some(Err(WalkError { path, source }));
            }
            Err(error) => unreachable!("{error}"),
        };
        let relative = Str::from(entry.relative().as_ref());
        let file_type = entry.file_type();
        let path = self.root.as_ref().map_or_else(
            || AbsolutePathBuf::new(entry.into_path()).expect(UNDER_ROOT),
            |root| root.join(relative.as_str()),
        );
        Some(Ok(WalkEntry { path, relative, file_type }))
    }
}
