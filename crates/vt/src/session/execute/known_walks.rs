//! Remembers which files globs matched, so that lookups of a run that need the
//! same glob don't all read the same folders and match their entries.
//!
//! What a walk found is used again only if everything it depends on has the same
//! [`FileVersion`]: every folder it read and every file it matched. A lookup
//! checks all of them, each time. So it sees every change that was finished
//! before it started, whoever made it, as if it had walked the folders itself.
//! [`FingerprintReader`] relies on versions in the same way when it reuses the
//! hash of a file or the listing of a folder.
//!
//! Windows walks every time: see `is_older_than` in its [`file_version`] module.
//!
//! [`file_version`]: super::file_version
//! [`FingerprintReader`]: super::fingerprint_reader::FingerprintReader

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
    time::{Duration, SystemTime},
};

use dashmap::DashMap;
use rustc_hash::{FxBuildHasher, FxHashSet};
use vt_path::{AbsolutePath, RelativePathBuf};
use vt_str::Str;

use super::file_version::FileVersion;

/// How long before a walk everything it depends on must have changed last.
/// Otherwise a change during the walk, or one in the same tick of the file
/// system's clock as the last one, could go unnoticed. The slowest clocks tick
/// every two seconds.
const SETTLED_FOR: Duration = Duration::from_secs(3);

/// The files that globs match, with hashes of their contents.
pub type Files = BTreeMap<RelativePathBuf, u64>;

/// A positive glob and the negative globs.
type GlobKey = (Str, BTreeSet<Str>);

/// What the walks of a run found. All of them start at the workspace root.
#[derive(Debug)]
pub struct KnownWalks {
    /// `None` for a glob that was walked once. It's only remembered when it is
    /// needed again, since most globs belong to a single task.
    walks: DashMap<GlobKey, Option<Arc<Walk>>, FxBuildHasher>,
    settled_for: Duration,
}

type Versions = Box<[(Arc<AbsolutePath>, FileVersion)]>;

#[derive(Debug)]
struct Walk {
    files: Arc<Files>,
    dependencies: Versions,
}

/// The paths that a walk depends on, or `None` if they aren't needed.
#[derive(Debug, Default)]
pub struct Dependencies(Option<FxHashSet<Arc<AbsolutePath>>>);

impl Default for KnownWalks {
    fn default() -> Self {
        Self { walks: DashMap::default(), settled_for: SETTLED_FOR }
    }
}

impl KnownWalks {
    /// The files that `glob` matches. Unless they're known, `walk` finds them, and
    /// adds what it depends on.
    pub fn files(
        &self,
        glob: &Str,
        negative_globs: &BTreeSet<Str>,
        walk: impl FnOnce(&mut Dependencies) -> anyhow::Result<Files>,
    ) -> anyhow::Result<Arc<Files>> {
        let key = (glob.clone(), negative_globs.clone());
        // Other lookups needn't wait while this one looks at the files.
        let known = self.walks.get(&key).map(|known| known.clone());
        if let Some(Some(known)) = &known
            && known.is_current()
        {
            return Ok(Arc::clone(&known.files));
        }
        let started = SystemTime::now();
        let mut dependencies = Dependencies(known.map(|_| FxHashSet::default()));
        let files = Arc::new(walk(&mut dependencies)?);
        let walk = dependencies
            .versions(started, self.settled_for)
            .map(|dependencies| Arc::new(Walk { files: Arc::clone(&files), dependencies }));
        self.walks.insert(key, walk);
        Ok(files)
    }
}

impl Walk {
    fn is_current(&self) -> bool {
        self.dependencies
            .iter()
            .all(|(path, version)| FileVersion::of_path(path).as_ref() == Some(version))
    }
}

impl Dependencies {
    /// Whether [`Self::add`] does anything.
    pub const fn are_needed(&self) -> bool {
        self.0.is_some()
    }

    /// Adds a folder that the walk reads, or a file that it matched.
    pub fn add(&mut self, path: &AbsolutePath) {
        if let Some(paths) = &mut self.0
            && !paths.contains(path)
        {
            paths.insert(path.into());
        }
    }

    /// The versions of all paths, or `None` if one of them can't be known, or
    /// may have changed less than `settled_for` before the walk, which started
    /// at `started`. `None` too if there are no paths: the folder where the walk
    /// was to start is missing.
    fn versions(self, started: SystemTime, settled_for: Duration) -> Option<Versions> {
        let settled = started.checked_sub(settled_for)?;
        self.0
            .filter(|paths| !paths.is_empty())?
            .into_iter()
            .map(|path| {
                let version = FileVersion::of_path(&path)?;
                version.is_older_than(settled).then_some((path, version))
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use std::{cell::Cell, fs, thread};

    use tempfile::TempDir;
    use vt_path::AbsolutePathBuf;

    use super::{
        super::{fingerprint_reader::FingerprintReader, glob::compute_globbed_inputs},
        *,
    };

    fn globs(globs: &[&str]) -> BTreeSet<Str> {
        globs.iter().map(|glob| Str::from(*glob)).collect()
    }

    fn workspace() -> (TempDir, AbsolutePathBuf) {
        let dir = TempDir::new().unwrap();
        let root = AbsolutePathBuf::new(fs::canonicalize(dir.path()).unwrap()).unwrap();
        (dir, root)
    }

    /// Makes many different changes, and compares what a reader that knows
    /// earlier walks finds after each with what a new one finds.
    #[test]
    fn known_walks_find_what_a_new_walk_finds() {
        const FOLDERS: [&str; 6] = ["a", "a/b", "a/b/c", "skipped", "skipped/d", "link"];
        const NAMES: [&str; 4] = ["x.ts", "y.ts", "z.log", "sub"];
        // Longer than a tick of the clocks of the usual file systems.
        const SETTLED_FOR: Duration = Duration::from_millis(20);

        // The changes are the same in every run of the test (xorshift).
        let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
        let mut random = move |below: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            usize::try_from(seed % u64::try_from(below).unwrap()).unwrap()
        };

        let (_dir, root) = workspace();
        let patterns = [
            (globs(&["**/*.ts"]), globs(&["skipped/**"])),
            (globs(&["a/**", "**/*.log"]), globs(&[])),
            (globs(&["a/b/**/*.ts", "a/x.ts"]), globs(&["**/c/**"])),
            (globs(&["link/**", "missing/**"]), globs(&[])),
        ];
        let known = FingerprintReader::with_known_walks(KnownWalks {
            walks: DashMap::default(),
            settled_for: SETTLED_FOR,
        });
        for folder in &FOLDERS[..5] {
            fs::create_dir_all(root.join(folder)).unwrap();
            fs::write(root.join(folder).join("x.ts"), "0").unwrap();
        }
        let (mut found, mut known_walks) = (BTreeSet::new(), 0);
        for _ in 0..60 {
            for _ in 0..=random(2) {
                let folder = root.join(FOLDERS[random(FOLDERS.len())]);
                let path = folder.join(NAMES[random(NAMES.len())]);
                // Most of these fail when something else is there. That's fine.
                match random(16) {
                    0 => drop(fs::remove_dir_all(&folder)),
                    1 => drop(fs::remove_file(&path)),
                    2 => drop(fs::create_dir(&path)),
                    3 => drop(fs::rename(&folder, root.join("moved"))),
                    4 => drop(fs::rename(root.join("moved"), &folder)),
                    #[cfg(unix)]
                    5 => drop(std::os::unix::fs::symlink(root.join("a"), &path)),
                    #[cfg(unix)]
                    6 if fs::symlink_metadata(&folder).is_err() => {
                        drop(std::os::unix::fs::symlink(root.join("a/b"), &folder));
                    }
                    content => {
                        drop(fs::create_dir_all(&folder));
                        // The same size every time, so only the times change.
                        drop(fs::write(&path, content.to_string()));
                    }
                }
            }
            #[expect(
                clippy::disallowed_methods,
                reason = "waits for the clock of the file system"
            )]
            thread::sleep(SETTLED_FOR + Duration::from_millis(5));
            // The second walk is remembered, and the third is only looked up.
            for _ in 0..3 {
                for (positive, negative) in &patterns {
                    let expected = compute_globbed_inputs(
                        &FingerprintReader::default(),
                        &root,
                        positive,
                        negative,
                    )
                    .unwrap();
                    let files = compute_globbed_inputs(&known, &root, positive, negative).unwrap();
                    assert_eq!(files, expected);
                    found.insert(files);
                }
            }
            known_walks += known.known_walks().walks.iter().filter(|walk| walk.is_some()).count();
        }
        // Otherwise the comparison shows little.
        assert!(found.len() > 40, "{} different results", found.len());
        assert!(known_walks > 100 || cfg!(windows), "{known_walks} walks were known");
    }

    /// A folder with nothing in it decides which files are found too, and so
    /// does the target of the link that a walk starts at.
    #[cfg(unix)]
    #[test]
    fn files_added_to_empty_folders_are_found() {
        const SETTLED_FOR: Duration = Duration::from_millis(20);
        let (_dir, root) = workspace();
        fs::create_dir_all(root.join("a/empty")).unwrap();
        fs::create_dir(root.join("target")).unwrap();
        std::os::unix::fs::symlink(root.join("target"), root.join("link")).unwrap();
        let known = FingerprintReader::with_known_walks(KnownWalks {
            settled_for: SETTLED_FOR,
            ..KnownWalks::default()
        });
        #[expect(clippy::disallowed_methods, reason = "waits for the clock of the file system")]
        let settle = || thread::sleep(SETTLED_FOR + Duration::from_millis(5));
        for (glob, file) in [("a/**", "a/empty/x.ts"), ("link/**", "target/x.ts")] {
            settle();
            let count = || {
                compute_globbed_inputs(&known, &root, &globs(&[glob]), &BTreeSet::new())
                    .unwrap()
                    .len()
            };
            assert_eq!([(); 3].map(|()| count()), [0; 3]);
            let walks = &known.known_walks().walks;
            assert!(walks.get(&(glob.into(), BTreeSet::new())).unwrap().is_some());
            fs::write(root.join(file), "").unwrap();
            assert_eq!(count(), 1, "{file}");
        }
    }

    /// Finds the files of a glob, and returns whether that took a walk.
    fn walks(known: &KnownWalks, root: &AbsolutePath) -> bool {
        let walked = Cell::new(false);
        let walk = |dependencies: &mut Dependencies| {
            walked.set(true);
            dependencies.add(root);
            Ok(Files::new())
        };
        known.files(&"*".into(), &BTreeSet::new(), walk).unwrap();
        walked.get()
    }

    #[cfg(unix)]
    #[test]
    fn walks_again_only_after_a_change() {
        let (_dir, root) = workspace();
        let known = KnownWalks { settled_for: Duration::from_millis(20), ..KnownWalks::default() };
        #[expect(clippy::disallowed_methods, reason = "waits for the clock of the file system")]
        let settle = || thread::sleep(Duration::from_millis(25));
        settle();
        assert_eq!([(); 4].map(|()| walks(&known, &root)), [true, true, false, false]);
        fs::write(root.join("new.txt"), "").unwrap();
        settle();
        assert_eq!([(); 3].map(|()| walks(&known, &root)), [true, false, false]);
    }

    /// The next change could fall into the same tick of the clock.
    #[test]
    fn walk_of_a_folder_that_just_changed_is_not_known() {
        let (_dir, root) = workspace();
        let known = KnownWalks::default();
        assert_eq!([(); 4].map(|()| walks(&known, &root)), [true; 4]);
    }
}
