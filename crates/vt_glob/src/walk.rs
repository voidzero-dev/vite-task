//! Walking a folder for the files that path globs select.
//!
//! [`PathGlobWalk`] yields every entry under a root that is not a folder —
//! files, symlinks and the rest — whose root-relative path matches an include
//! pattern and no exclude pattern. Folders are walked, never yielded.
//!
//! Backed by `globstar-walk`, which starts at each pattern's literal head and
//! skips folders no include pattern can reach. An exclude pattern leaves out
//! the paths it matches, not what is below them: `src/.hidden` keeps
//! `src/.hidden/a.ts`. One that matches everything below a folder, as
//! `dist/**` does, leaves out the folder whole, so the walk skips it unread.
//!
//! Symlinks are not followed: a link is yielded as itself, wherever it leads,
//! and a link to a folder is not walked into. A path a pattern spells out is
//! the exception: the walk for `dist/**` reads through a link at `dist`, and a
//! literal path names whatever it links to. A link yielded is matched as a
//! file, so the exclude pattern `dist/**` keeps a link at `dist`, and `dist`
//! leaves it out.
//!
//! Patterns are read as in [`crate::path`], except that the walker reads an
//! include pattern's empty, `.` and `..` components: `./src/*` is `src/*`,
//! `a/../b/*` is `b/*` and `src/` is `src/**`. A leading `/`, or a `..` above
//! the root or after a wildcard, makes the pattern an error.

use std::{fs, io};

use globstar::Glob;
use globstar_walk::{Walk, WalkError as WalkerError, WalkOptions};
use vt_path::{AbsolutePath, AbsolutePathBuf};
use vt_str::Str;

use crate::path::{PathGlobError, compile, literal_bang};

/// An entry a [`PathGlobWalk`] yielded.
#[derive(Debug)]
pub struct WalkEntry {
    /// The entry's absolute path, under the walk's root.
    pub path: AbsolutePathBuf,
    /// The entry's path from the root, `/`-separated: the text the patterns
    /// matched.
    pub relative: Vec<u8>,
    /// The entry's type, symlinks not followed, except at a pattern's literal
    /// head.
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
    /// The kind of the underlying I/O error.
    #[must_use]
    pub fn kind(&self) -> io::ErrorKind {
        self.source.kind()
    }
}

/// The non-folder entries under a root that glob patterns select, each once,
/// in no particular order.
#[derive(Debug)]
pub struct PathGlobWalk {
    walk: Walk,
    /// The root, when the walk spells it otherwise (with a `.` or a `..`): the
    /// paths it yields are rebuilt under it.
    rebase: Option<AbsolutePathBuf>,
    /// The union of the exclude patterns the walker would read otherwise,
    /// matched on each path it yields.
    exclude: Option<Glob>,
}

impl PathGlobWalk {
    /// A walk of `root` for the entries matching any of `include` and none of
    /// `exclude`, both relative to `root`.
    ///
    /// # Errors
    /// Returns an error if any glob pattern is invalid.
    pub fn new<'p>(
        root: &AbsolutePath,
        include: impl IntoIterator<Item = &'p str>,
        exclude: impl IntoIterator<Item = &'p str>,
    ) -> Result<Self, PathGlobError> {
        let include =
            include.into_iter().map(|pattern| (literal_bang(pattern), pattern)).collect::<Vec<_>>();
        // The walker leaves out each entry an ignore entry matches, as an
        // exclude pattern does, and skips a folder unread when they match
        // everything below it. It reads an empty, `.` or `..` component
        // otherwise than `compile` does (`a/` as `a/**`, `./a` as `a`), so a
        // pattern with one is matched on each path the walk yields instead.
        let (ignored, matched): (Vec<_>, Vec<_>) = exclude.into_iter().partition(|pattern| {
            pattern.split('/').all(|component| !matches!(component, "" | "." | ".."))
        });
        let ignore =
            ignored.into_iter().map(|pattern| (literal_bang(pattern), pattern)).collect::<Vec<_>>();
        let options = WalkOptions {
            dot: true,
            follow_symlinks: false,
            ignore: ignore.iter().map(|(entry, _)| entry.as_ref().to_owned()).collect(),
            ..WalkOptions::new(root.as_path())
        };
        let walk = Walk::from_patterns(include.iter().map(|(member, _)| member), options);
        let walk = walk.map_err(|error| match error {
            // The reason also covers a pattern the walker refuses, which has no
            // `GlobError`.
            WalkerError::InvalidPattern { pattern, reason, .. } => {
                let written = include
                    .iter()
                    .chain(&ignore)
                    .find(|(member, _)| *member == pattern.as_str())
                    .map_or(pattern.as_str(), |(_, written)| written);
                PathGlobError { pattern: Str::from(written), source: reason.into() }
            }
            // The root is absolute, so the walker never has to make it so.
            error => unreachable!("{error}"),
        })?;
        let exclude = if matched.is_empty() { None } else { Some(compile(matched)?) };
        let rebase = (walk.cwd().as_os_str() != root.as_path().as_os_str())
            .then(|| root.to_absolute_path_buf());
        Ok(Self { walk, rebase, exclude })
    }
}

impl Iterator for PathGlobWalk {
    type Item = Result<WalkEntry, WalkError>;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            let entry = match self.walk.next()? {
                Ok(entry) => entry,
                Err(WalkerError::Io { path, source }) => {
                    let Some(path) = AbsolutePathBuf::new(path) else { continue };
                    return Some(Err(WalkError { path, source }));
                }
                Err(error) => unreachable!("{error}"),
            };
            let file_type = entry.file_type();
            let relative = entry.relative().into_owned();
            if self.exclude.as_ref().is_some_and(|exclude| exclude.is_match(relative.as_bytes())) {
                continue;
            }
            let path = match &self.rebase {
                Some(root) => root.join(&relative),
                None => AbsolutePathBuf::new(entry.into_path())?,
            };
            return Some(Ok(WalkEntry { path, relative: relative.into_bytes(), file_type }));
        }
    }
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;

    fn workspace(files: &[&str]) -> (TempDir, AbsolutePathBuf) {
        let dir = TempDir::new().unwrap();
        let root = AbsolutePathBuf::new(dir.path().to_path_buf()).unwrap();
        for file in files {
            let path = root.join(file);
            fs::create_dir_all(path.parent().unwrap().as_path()).unwrap();
            fs::write(path.as_path(), file).unwrap();
        }
        (dir, root)
    }

    fn walk(root: &AbsolutePath, include: &[&str], exclude: &[&str]) -> Vec<Str> {
        let mut found = PathGlobWalk::new(root, include.iter().copied(), exclude.iter().copied())
            .unwrap()
            .map(|entry| {
                let entry = entry.unwrap();
                let relative = Str::from(std::str::from_utf8(&entry.relative).unwrap());
                assert_eq!(entry.path.as_path(), root.join(relative.as_str()).as_path());
                relative
            })
            .collect::<Vec<_>>();
        found.sort();
        found.dedup();
        found
    }

    const FILES: &[&str] = &[
        "package.json",
        ".env",
        "src/index.ts",
        "src/index.test.ts",
        "src/.hidden/a.ts",
        "src/lib/util.ts",
        "dist/out.js",
        "node_modules/dep/index.js",
        "packages/[lib]/src/main.ts",
    ];

    #[test]
    fn walks_the_selected_files() {
        let (_dir, root) = workspace(FILES);
        assert_eq!(
            walk(&root, &["src/**/*.ts"], &["**/*.test.ts"]),
            ["src/.hidden/a.ts", "src/index.ts", "src/lib/util.ts"]
        );
        assert_eq!(walk(&root, &["**/*.js"], &["**/node_modules/**"]), ["dist/out.js"]);
        assert_eq!(walk(&root, &["*"], &[]), [".env", "package.json"]);
        assert_eq!(
            walk(&root, &["src/index.ts", "package.json"], &[]),
            ["package.json", "src/index.ts"]
        );
        assert_eq!(
            walk(&root, &["packages/\\[lib\\]/src/*.ts"], &[]),
            ["packages/[lib]/src/main.ts"]
        );
        assert_eq!(
            walk(&root, &["src/**", "dist/**"], &["src/lib/**", "src/.hidden"]),
            ["dist/out.js", "src/.hidden/a.ts", "src/index.test.ts", "src/index.ts"]
        );
        assert_eq!(
            walk(&root, &["missing/**", "package.json/x", "src/nope.ts"], &[]),
            [] as [&str; 0]
        );
        assert_eq!(walk(&root, &[], &[]), [] as [&str; 0]);
        // A root spelled with a `..` keeps its spelling in the paths.
        assert_eq!(walk(&root.join("src/.."), &["src/index.ts"], &[]), ["src/index.ts"]);
    }

    #[test]
    fn a_pattern_the_walker_refuses_is_an_error() {
        let (_dir, root) = workspace(&["src/a/x.ts"]);
        for pattern in ["src/*/../x.ts", "../x/*"] {
            let error = PathGlobWalk::new(&root, [pattern], []).unwrap_err();
            assert_eq!(
                error.to_string(),
                vt_str::format!("invalid glob pattern '{pattern}'").as_str()
            );
        }
    }

    #[test]
    fn a_trailing_globstar_excludes_the_folder_it_names() {
        let (_dir, root) = workspace(&["dist/a.js", "dist/sub/b.js"]);
        assert_eq!(walk(&root, &["**"], &["dist/**"]), [] as [&str; 0]);
        assert_eq!(walk(&root, &["**"], &["dist/sub"]), ["dist/a.js", "dist/sub/b.js"]);
        assert_eq!(walk(&root, &["**"], &["dist/s*"]), ["dist/a.js", "dist/sub/b.js"]);
        assert_eq!(walk(&root, &["**"], &["dist/**/*"]), [] as [&str; 0]);
        assert_eq!(walk(&root, &["**"], &["./dist/**", "dist/"]), ["dist/a.js", "dist/sub/b.js"]);
        // A file named `dist` is not in the folder `dist`.
        let (_dir, root) = workspace(&["dist", "keep.js"]);
        assert_eq!(walk(&root, &["**"], &["dist/**"]), ["dist", "keep.js"]);
        assert_eq!(walk(&root, &["dist/**"], &[]), [] as [&str; 0]);
    }

    fn symlink(target: &str, link: &AbsolutePath, directory: bool) {
        #[cfg(unix)]
        {
            let _ = directory;
            std::os::unix::fs::symlink(target, link.as_path()).unwrap();
        }
        // Windows resolves a link's target with `\` only.
        #[cfg(windows)]
        {
            let target = target.replace('/', "\\");
            if directory {
                std::os::windows::fs::symlink_dir(target, link.as_path()).unwrap();
            } else {
                std::os::windows::fs::symlink_file(target, link.as_path()).unwrap();
            }
        }
    }

    #[test]
    fn a_link_is_matched_as_itself() {
        let (_dir, root) = workspace(&["real/a.js", "keep.js"]);
        symlink("real", &root.join("dist"), true);
        symlink("real/a.js", &root.join("out"), false);
        // Wherever it leads, a link is not a folder here.
        assert_eq!(
            walk(&root, &["**"], &["dist/**", "out/**"]),
            ["dist", "keep.js", "out", "real/a.js"]
        );
        assert_eq!(walk(&root, &["**"], &["dist", "out"]), ["keep.js", "real/a.js"]);
    }

    #[test]
    fn a_literal_path_names_what_it_links_to() {
        let (_dir, root) = workspace(&["real.json"]);
        symlink("real.json", &root.join("config.json"), false);
        symlink("missing.json", &root.join("gone.json"), false);
        let types = |pattern: &str| {
            PathGlobWalk::new(&root, [pattern], [])
                .unwrap()
                .map(|entry| entry.unwrap().file_type)
                .collect::<Vec<_>>()
        };
        // Spelled out, a link is what it links to; matched by a wildcard, a link.
        assert!(types("config.json")[0].is_file());
        assert!(types("config*")[0].is_symlink());
        // A link to nothing names nothing.
        assert_eq!(types("gone.json"), [] as [fs::FileType; 0]);
    }

    #[test]
    fn links_are_yielded_not_followed_but_a_literal_head_follows_them() {
        let (_dir, root) = workspace(&["real/a.js", "real/sub/b.js", "dist/own.js"]);
        symlink("../real", &root.join("dist/linked"), true);
        symlink("real", &root.join("alias"), true);
        assert_eq!(walk(&root, &["dist/**"], &[]), ["dist/linked", "dist/own.js"]);
        // A literal head is reached with links followed.
        assert_eq!(walk(&root, &["alias/**/*.js"], &[]), ["alias/a.js", "alias/sub/b.js"]);
        assert_eq!(walk(&root, &["dist/linked/a.js"], &[]), ["dist/linked/a.js"]);
        let entry = PathGlobWalk::new(&root, ["dist/*"], [])
            .unwrap()
            .map(Result::unwrap)
            .find(|entry| entry.relative == b"dist/linked")
            .unwrap();
        assert!(entry.file_type.is_symlink());
    }
}
