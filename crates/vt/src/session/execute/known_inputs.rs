//! What the lookups of a run found out about inputs, for later lookups.
//!
//! The tasks of a workspace mostly share their inputs, so when they all hit the
//! cache, their lookups would check the same paths over and over.
//! [`super::quiet_period`] defines how long a finding may be reused. Nothing
//! that a new entry records comes from here.

use std::{
    collections::{BTreeMap, BTreeSet},
    hash::BuildHasher as _,
    sync::{
        Arc,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
};

use dashmap::{DashMap, Entry};
use rustc_hash::FxBuildHasher;
use vt_path::{AbsolutePath, RelativePathBuf};
use vt_str::Str;

use super::{
    fingerprint::InferredInput,
    fingerprint_reader::{FingerprintReader, SHARD_COUNT},
    glob::compute_globbed_inputs,
    quiet_period::Moment,
};

/// The files that a task's `input` globs match.
#[derive(Debug)]
pub struct GlobbedInputs {
    /// The files with their hashes.
    pub files: Arc<Files>,
    /// Whether an earlier lookup found some of them. Then a new entry must not
    /// record them.
    pub reused: bool,
}

type Files = BTreeMap<RelativePathBuf, u64>;

/// A positive glob, together with the negative globs.
type GlobKey = (Str, BTreeSet<Str>);

/// How many bits [`KnownInputs::checked_paths`] has, enough for hundreds of
/// thousands of paths.
const CHECKED_PATHS_BITS: usize = 1 << 21;

#[derive(Debug)]
pub struct KnownInputs {
    /// One bit per hash of a path. See [`Self::is_shared`].
    checked_paths: Box<[AtomicU64]>,
    /// The inferred inputs that were unchanged, as the entries record them, and
    /// when. Tasks can record the same path differently, such as with and
    /// without its listing.
    unchanged: DashMap<RelativePathBuf, Vec<(InferredInput, Moment)>, FxBuildHasher>,
    /// The files that each glob matched, and when. The entry is locked during the
    /// walk, so that lookups that need the same one wait for it.
    globs: DashMap<GlobKey, (Arc<Files>, Moment), FxBuildHasher>,
    /// How many lookups hit, and how many had to walk their globs after all. See
    /// [`Self::should_reuse_globs`].
    hits: AtomicUsize,
    wasted_reuses: AtomicUsize,
}

impl Default for KnownInputs {
    fn default() -> Self {
        Self {
            checked_paths: (0..CHECKED_PATHS_BITS / 64).map(|_| AtomicU64::new(0)).collect(),
            unchanged: DashMap::with_hasher_and_shard_amount(FxBuildHasher, SHARD_COUNT),
            globs: DashMap::with_hasher_and_shard_amount(FxBuildHasher, SHARD_COUNT),
            hits: AtomicUsize::new(0),
            wasted_reuses: AtomicUsize::new(0),
        }
    }
}

impl KnownInputs {
    /// Whether a lookup called this for `path` before. The others don't need to
    /// remember what they find: remembering an input costs up to a fifth of
    /// checking it, which is wasted if only one task has it. Rarely, two paths
    /// have the same hash, and then this is `true` too early.
    pub fn is_shared(&self, path: &RelativePathBuf) -> bool {
        let hash = FxBuildHasher.hash_one(path);
        #[expect(clippy::cast_possible_truncation, reason = "the remainder fits")]
        let bit = (hash % CHECKED_PATHS_BITS as u64) as usize;
        let mask = 1 << (bit % 64);
        self.checked_paths[bit / 64].fetch_or(mask, Ordering::Relaxed) & mask != 0
    }

    /// Whether `input`, recorded for `path`, is known to be unchanged.
    pub fn is_unchanged(
        &self,
        lookup: Moment,
        path: &RelativePathBuf,
        input: &InferredInput,
    ) -> bool {
        self.unchanged.get(path).is_some_and(|known| {
            known.iter().any(|(known, found)| known == input && lookup.may_reuse(*found))
        })
    }

    /// Remembers that `input`, recorded for `path`, was unchanged at `found`.
    pub fn add_unchanged(&self, found: Moment, path: &RelativePathBuf, input: &InferredInput) {
        let mut known = self.unchanged.entry(path.clone()).or_default();
        if let Some((_, last_found)) = known.iter_mut().find(|(known, _)| known == input) {
            *last_found = found;
        } else {
            known.push((input.clone(), found));
        }
    }

    /// Whether a lookup should reuse the files of globs. A task that misses has
    /// to walk its globs again, so when most tasks miss, as with an empty cache,
    /// reusing them only takes time.
    pub fn should_reuse_globs(&self) -> bool {
        self.wasted_reuses.load(Ordering::Relaxed) <= self.hits.load(Ordering::Relaxed)
    }

    /// Counts a lookup that hit.
    pub fn add_hit(&self) {
        self.hits.fetch_add(1, Ordering::Relaxed);
    }

    /// Counts a lookup that missed, so it has to walk its globs again.
    pub fn add_wasted_reuse(&self) {
        self.wasted_reuses.fetch_add(1, Ordering::Relaxed);
    }

    /// Like [`compute_globbed_inputs`], but walks only the globs that aren't
    /// known. Without `lookup`, all of them are walked, and nothing is
    /// remembered.
    pub fn globbed_inputs(
        &self,
        lookup: Option<Moment>,
        reader: &FingerprintReader,
        root: &AbsolutePath,
        positive_globs: &BTreeSet<Str>,
        negative_globs: &BTreeSet<Str>,
    ) -> anyhow::Result<GlobbedInputs> {
        let Some(lookup) = lookup else {
            let files = compute_globbed_inputs(reader, root, positive_globs, negative_globs)?;
            return Ok(GlobbedInputs { files: Arc::new(files), reused: false });
        };
        let mut all = GlobbedInputs { files: Arc::default(), reused: false };
        for glob in positive_globs {
            let (files, reused) = self.files_of_glob(lookup, reader, root, glob, negative_globs)?;
            all.reused |= reused;
            if all.files.is_empty() {
                all.files = files;
            } else {
                Arc::make_mut(&mut all.files)
                    .extend(files.iter().map(|(path, hash)| (path.clone(), *hash)));
            }
        }
        Ok(all)
    }

    /// The files that `glob` matches, and whether they were known.
    fn files_of_glob(
        &self,
        lookup: Moment,
        reader: &FingerprintReader,
        root: &AbsolutePath,
        glob: &Str,
        negative_globs: &BTreeSet<Str>,
    ) -> anyhow::Result<(Arc<Files>, bool)> {
        let entry = self.globs.entry((glob.clone(), negative_globs.clone()));
        if let Entry::Occupied(known) = &entry {
            let (files, found) = known.get();
            if lookup.may_reuse(*found) {
                return Ok((Arc::clone(files), true));
            }
        }
        let found = lookup.now();
        let positive_globs = BTreeSet::from([glob.clone()]);
        let files = compute_globbed_inputs(reader, root, &positive_globs, negative_globs)?;
        let files = Arc::new(files);
        entry.insert((Arc::clone(&files), found));
        Ok((files, false))
    }
}

#[cfg(test)]
mod tests {
    use std::{fs, time::Duration};

    use rustc_hash::{FxHashMap, FxHashSet};
    use tempfile::TempDir;
    use vt_glob::path::PathGlobSet;
    use vt_path::AbsolutePathBuf;

    use super::{
        super::{
            fingerprint::{PathRead, PostRunFingerprint},
            quiet_period::QuietPeriods,
            rebuildable::Rebuildable,
        },
        *,
    };
    use crate::session::cache::{CacheEntryValue, FileCheck};

    const FOLDERS: [&str; 3] = ["a", "a/b", "c"];
    const NAMES: [&str; 4] = ["x.ts", "y.ts", "z.log", "missing"];

    /// A task that read `reads`, and its cache entry.
    struct Task {
        positive_globs: BTreeSet<Str>,
        negative_globs: BTreeSet<Str>,
        reads: Vec<(RelativePathBuf, PathRead)>,
        entry: Option<CacheEntryValue>,
    }

    impl Task {
        fn new(positive: &[&str], negative: &[&str], folders: &[&str], lists: bool) -> Self {
            let globs = |globs: &[&str]| globs.iter().map(|glob| Str::from(*glob)).collect();
            let read = |path: &str, read_dir_entries| {
                (RelativePathBuf::new(path).unwrap(), PathRead { read_dir_entries })
            };
            let reads = folders.iter().flat_map(|folder| {
                NAMES
                    .map(|name| read(&vt_str::format!("{folder}/{name}"), false))
                    .into_iter()
                    .chain([read(folder, lists)])
            });
            Self {
                positive_globs: globs(positive),
                negative_globs: globs(negative),
                reads: reads.collect(),
                entry: None,
            }
        }

        /// Makes the entry match the files.
        fn run(&mut self, root: &AbsolutePath) {
            let reader = FingerprintReader::default();
            let globbed_inputs =
                compute_globbed_inputs(&reader, root, &self.positive_globs, &self.negative_globs)
                    .unwrap();
            let post_run_fingerprint = PostRunFingerprint::create(
                &reader,
                &self.reads.iter().cloned().collect(),
                &Rebuildable::default(),
                &PathGlobSet::new(&self.negative_globs).unwrap(),
                &FxHashSet::default(),
                root,
                None,
                &globbed_inputs,
                BTreeMap::new(),
                BTreeMap::new(),
            )
            .unwrap();
            self.entry = Some(CacheEntryValue {
                post_run_fingerprint,
                std_outputs: Arc::new([]),
                duration: Duration::ZERO,
                globbed_inputs,
                output_archive: None,
            });
        }

        /// Looks the entry up as a run does. Returns whether it's a hit, and
        /// whether globs were reused.
        fn look_up(
            &self,
            root: &AbsolutePath,
            known: &KnownInputs,
            lookup: Option<Moment>,
        ) -> (bool, bool) {
            // It isn't shared, so this only tests the known inputs, not whether
            // file times show every change.
            let reader = FingerprintReader::default();
            let (positive, negative) = (&self.positive_globs, &self.negative_globs);
            let GlobbedInputs { files, reused } =
                known.globbed_inputs(lookup, &reader, root, positive, negative).unwrap();
            let checked = self.entry.as_ref().unwrap().validate(
                &reader,
                &FxHashMap::default(),
                &files,
                &PathGlobSet::new(negative).unwrap(),
                root,
                None,
                FileCheck::First,
                lookup.map(|lookup| (known, lookup)),
            );
            (checked.unwrap().changes.is_empty(), reused)
        }
    }

    /// Makes many different changes, each followed by lookups that reuse what
    /// the others found. Every lookup must find the same as one that reuses
    /// nothing.
    #[test]
    fn lookups_find_the_same_with_and_without_known_inputs() {
        // The changes are the same in every run of the test (xorshift).
        let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
        let mut random = move |below: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            usize::try_from(seed % u64::try_from(below).unwrap()).unwrap()
        };

        let dir = TempDir::new().unwrap();
        let root = AbsolutePathBuf::new(dir.path().to_path_buf()).unwrap();
        for folder in FOLDERS {
            fs::create_dir_all(root.join(folder)).unwrap();
            for name in &NAMES[..3] {
                fs::write(root.join(folder).join(name), "0").unwrap();
            }
        }
        let mut tasks = [
            Task::new(&[], &[], &FOLDERS, false),
            Task::new(&[], &[], &FOLDERS[..2], true),
            Task::new(&[], &["**/*.log"], &FOLDERS, true),
            Task::new(&["**/*.ts"], &[], &[], false),
            Task::new(&["**/*.ts", "c/**"], &["a/b/**"], &[], false),
            Task::new(&["**/*.ts", "c/**"], &[], &FOLDERS[2..], true),
        ];
        for task in &mut tasks {
            task.run(&root);
        }

        let (periods, known) = (QuietPeriods::default(), KnownInputs::default());
        let (mut hits, mut misses, mut reused_globs, mut reused_inputs) = (0, 0, 0, 0);
        for _ in 0..80 {
            let changing_files = periods.start_changing_files();
            let folder = root.join(FOLDERS[random(FOLDERS.len())]);
            let path = folder.join(NAMES[random(NAMES.len())]);
            match random(3) {
                0 => drop(fs::remove_file(&path)),
                // Few different contents, so that some changes are undone.
                content => fs::write(&path, content.to_string()).unwrap(),
            }
            tasks[random(tasks.len())].run(&root);
            drop(changing_files);

            for _ in 0..8 {
                let task = &tasks[random(tasks.len())];
                let (expected, _) = task.look_up(&root, &known, None);
                let lookup = periods.start_lookup().unwrap();
                let inputs = &task.entry.as_ref().unwrap().post_run_fingerprint.inferred_inputs;
                reused_inputs += inputs
                    .iter()
                    .filter(|(path, input)| known.is_unchanged(lookup, path, input))
                    .count();
                let (is_hit, reused) = task.look_up(&root, &known, Some(lookup));
                assert_eq!(is_hit, expected);
                *(if is_hit { &mut hits } else { &mut misses }) += 1;
                reused_globs += usize::from(reused);
            }
        }
        // Otherwise the comparison shows nothing.
        assert!(hits > 50 && misses > 50, "{hits} hits, {misses} misses");
        assert!(
            reused_globs > 50 && reused_inputs > 50,
            "{reused_globs} globs, {reused_inputs} inputs"
        );
    }
}
