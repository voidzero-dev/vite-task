//! Walking a folder for the files that path globs select.
//!
//! [`PathGlobWalk`] yields the files and symlinks under a root that match an
//! include pattern and no exclude pattern. It wraps `globstar-walk`.
//!
//! Patterns are read as in [`crate::path`], except that `.`, `..` and empty
//! components are resolved: `./src/*` is `src/*`, and `src/` is `src/**`.
//!
//! An exclude pattern leaves out only the paths it matches, not what is below
//! them: `src/.hidden` keeps `src/.hidden/a.ts`. When it matches everything in
//! a folder, as `dist/**` does, the folder is skipped unread.
//!
//! Symlinks are yielded as themselves and matched as files, so an exclude
//! pattern `dist/**` keeps a link named `dist`. A walk goes into a link only
//! where an include pattern spells it out and goes on below it, such as `dist`
//! in `dist/*`.

use std::{fs, io};

use globstar_walk::{Walk, WalkError as WalkerError, WalkOptions};
use vt_path::{AbsolutePath, AbsolutePathBuf};
use vt_str::Str;

use crate::path::{PathGlobError, literal_bang};

/// An entry a [`PathGlobWalk`] yielded.
#[derive(Debug)]
pub struct WalkEntry {
    /// The entry's absolute path, under the walk's root.
    pub path: AbsolutePathBuf,
    /// The entry's path from the root, `/`-separated.
    pub relative: Str,
    /// The type of the entry itself, not of what a symlink leads to.
    pub file_type: fs::FileType,
}

impl WalkEntry {
    /// Whether the entry is a file or a symlink that leads to one.
    #[must_use]
    pub fn is_file(&self) -> bool {
        self.file_type.is_file()
            || (self.file_type.is_symlink()
                && fs::metadata(&self.path).is_ok_and(|meta| meta.is_file()))
    }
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
    /// Returns an error if a pattern is invalid or the walker refuses it, such
    /// as `..` after a wildcard.
    pub fn new<'p>(
        root: &AbsolutePath,
        include: impl IntoIterator<Item = &'p str>,
        exclude: impl IntoIterator<Item = &'p str>,
    ) -> Result<Self, PathGlobError> {
        let options = WalkOptions {
            dot: true,
            follow_symlinks: false,
            ignore: exclude.into_iter().map(|pattern| literal_bang(pattern).into_owned()).collect(),
            ..WalkOptions::new(root.as_path())
        };
        let include = include.into_iter().map(literal_bang);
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
