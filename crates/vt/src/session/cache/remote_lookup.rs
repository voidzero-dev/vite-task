//! The remote phase of a lookup, and what a run writes to the remote cache.
//!
//! A lookup reads the index of each of its lineages, fetches the selectors
//! this machine doesn't have, and probes the results their strong
//! fingerprints name. In parallel with the index it probes the fingerprints
//! the local phase already computed, so a machine that knows the task's
//! selector hits in one round trip.
//!
//! The lineages take turns in naming the selectors a lookup tries, so a
//! branch's own entries keep their place however many newer ones another
//! lineage lists. A run stores an index entry, and the selector with it, for
//! a selector that a lookup of its lineage wouldn't reach.
//!
//! A fetch names the partitions the run accepts, and each entry comes back
//! with the partition that holds it. A run that restores a result from a
//! partition it names, other than `protected` and its own, stores the result
//! again in its own (see [`RunScope::endorses`]).
//!
//! A task without inference has one selector, the empty one, whose strong
//! fingerprint follows from the pre-run fingerprint. Its lookup is one probe,
//! hit or miss: it reads no index, and its run stores none.
//!
//! A probe returns the entries of a result's key, one for each state of the
//! envs the task's tools asked for. The first whose checks pass is the hit.
//!
//! A lookup on a machine without a run of its own starts fetching the run
//! manifests of its lineages with its first requests. They explain a miss
//! that finds no result anywhere. A real run's task starts without waiting
//! for that reason: one that isn't ready when the lookup ends is read in the
//! background and goes into the run's summary.

use std::{
    collections::BTreeMap,
    ffi::OsStr,
    future::poll_fn,
    mem,
    pin::Pin,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    task::Poll,
    time::{Duration, Instant},
};

use futures_util::future::{join_all, join3};
use rustc_hash::{FxHashMap, FxHashSet};
use tokio::{
    sync::OnceCell,
    task::{AbortHandle, JoinHandle, JoinSet},
};
use tokio_util::sync::CancellationToken;
use tracing::Instrument as _;
use vt_casefold::EnvName;
use vt_path::{AbsolutePath, RelativePathBuf};
use vt_plan::remote_cache::ResolvedRemoteCacheConfig;
use vt_remote_cache::{Accept, Entry};
use vt_str::Str;

use super::{
    ArchiveFiles, BaselineDetails, CacheEntryKey, CacheEntryValue, CacheHit, CacheHitSource,
    CacheMiss, Comparison, Computed, ExecutionCache, FinishOrder, LateMissReason, Located, Lookup,
    MAX_CANDIDATES, Missed, deserialize_cache, list_outputs,
    model::{self, Digest, TrustClass},
    remote::{
        self, IndexEntry, ListedEntry, Manifest, ManifestTask, ReadError, RemoteEndpoint,
        StoreBlob, UploadError, decode_value, encode_value,
    },
    run_off_thread,
    scope::RunScope,
    store::{self, LocalStore, Used},
};
use crate::session::{event::RunKind, execute::selector::Selector};

/// How long the remote cache keeps an entry, unless config says otherwise:
/// the reference server's default.
const RETENTION: Duration = Duration::from_secs(7 * 24 * 60 * 60);

/// How long a run waits for the reasons of its misses in both stores: a dry
/// run before it shows each task, and a real run once its tasks are done,
/// for all the reasons that hadn't arrived when their tasks started.
const MANIFEST_WAIT: Duration = Duration::from_millis(300);

/// If set, a task waits for its miss reason for as long as the fetches take,
/// and the run fetches a lineage's manifests only once a miss needs them.
/// Internal: tests set this so that the reason and the requests they show
/// don't depend on the machine's speed.
const AWAIT_MISS_REASON_ENV: &str = "VP_RUN_INTERNAL_REMOTE_CACHE_AWAIT_MISS_REASON";

/// If set, a run waits for its late miss reasons for as long as their
/// fetches take, past [`MANIFEST_WAIT`]. Internal: tests set this so that
/// the summary they show doesn't depend on the machine's speed.
const AWAIT_LATE_MISS_REASONS_ENV: &str = "VP_RUN_INTERNAL_REMOTE_CACHE_AWAIT_LATE_MISS_REASONS";

/// `future`'s output, or `None` once `limit` has passed without one.
async fn within<T>(limit: Option<Duration>, future: impl Future<Output = T>) -> Option<T> {
    match limit {
        Some(limit) => tokio::time::timeout(limit, future).await.ok(),
        None => Some(future.await),
    }
}

/// How long a task waits for the reason of a miss in both stores before it
/// starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReasonWait {
    /// It doesn't wait. A reason that is ready when the lookup ends shows on
    /// the task's line, and a later one goes into the run's summary.
    None,
    /// Up to this long. A later reason is dropped.
    UpTo(Duration),
    /// For as long as the fetches take.
    Unlimited,
}

impl ReasonWait {
    /// The wait in a run of `run_kind`. `awaits` says that
    /// [`AWAIT_MISS_REASON_ENV`] is set.
    const fn of(run_kind: RunKind, awaits: bool) -> Self {
        match (awaits, run_kind) {
            (true, _) => Self::Unlimited,
            (false, RunKind::Real) => Self::None,
            // A dry run starts no task, and its lines are all it shows of a
            // miss.
            (false, RunKind::Dry) => Self::UpTo(MANIFEST_WAIT),
        }
    }
}

/// `future`'s output if it comes within `wait`, or else the rest of `future`,
/// which goes on from where the wait left it.
///
/// [`ReasonWait::None`] polls `future` once, so it gets what `future` has
/// without waiting for anything.
async fn waited<F: Future>(wait: ReasonWait, future: F) -> Result<F::Output, Pin<Box<F>>> {
    let mut future = Box::pin(future);
    let output = match wait {
        ReasonWait::None => poll_fn(|cx| Poll::Ready(future.as_mut().poll(cx))).await,
        ReasonWait::UpTo(limit) => {
            within(Some(limit), future.as_mut()).await.map_or(Poll::Pending, Poll::Ready)
        }
        ReasonWait::Unlimited => Poll::Ready(future.as_mut().await),
    };
    match output {
        Poll::Ready(output) => Ok(output),
        Poll::Pending => Err(future),
    }
}

/// How long a run waits for its manifests to be stored once its results
/// are. A manifest explains later misses and leads to no hit, so the run
/// doesn't retry it or report it.
const MANIFEST_STORE_WAIT: Duration = Duration::from_secs(5);

/// A lineage's list for a weak fingerprint, as a lookup read it: the
/// lineage, and the entries of the partitions the run accepts.
type LineageList = (Str, Vec<ListedEntry>);

/// What a lookup read of the remote index: which selectors each lineage
/// lists for the task, and which of them a lookup reaches. The run decides
/// from it what to store afterwards.
#[derive(Debug, Default)]
pub(super) struct RemoteView {
    /// The selectors the run's own lineage lists in the partitions that
    /// count (see [`RunScope::lists`]), with the time the newest entry of
    /// each was stored.
    own: FxHashMap<Digest, i64>,
    /// The selectors the default branch lists in those partitions.
    default_branch: FxHashSet<Digest>,
    /// The selectors that a lookup of these lists reaches on a machine with
    /// an empty local store: the ones it tries (see [`listed_selectors`]),
    /// without those the remote cache no longer has.
    reachable: FxHashSet<Digest>,
}

impl RemoteView {
    /// The view of `lists`. `missing` are the selectors that the lists name
    /// and the remote cache gave the lookup no usable form of.
    ///
    /// An entry lists its selector for a lineage only from `protected` or
    /// from the run's own partition. One that another run stored under the
    /// lineage's key, such as a merge queue's for the push that follows it,
    /// is a candidate for the lookup, and the run stores its own.
    fn new(scope: &RunScope, lists: &[LineageList], missing: &[Digest]) -> Self {
        let mut view = Self::default();
        let own = scope.index_lineage();
        for (lineage, entries) in lists {
            let lineage = Some(lineage);
            for entry in entries.iter().filter(|entry| scope.lists(entry.partition.as_ref())) {
                if lineage == Some(&own) {
                    let created = view.own.entry(entry.selector).or_insert(entry.created);
                    *created = (*created).max(entry.created);
                }
                if lineage == scope.default_branch.as_ref() {
                    view.default_branch.insert(entry.selector);
                }
            }
        }
        view.reachable = listed_selectors(lists, &[])
            .into_iter()
            .filter(|selector| !missing.contains(selector))
            .collect();
        view
    }

    /// Whether a run stores the selector `selector`, which a task that ran
    /// recorded or a remote hit went through, and an index entry for it in
    /// the run's own lineage, at the time `now`. It stores them when:
    ///
    /// - Neither the run's own lineage nor the default branch lists the
    ///   selector, in `protected` or in the run's own partition. Every run
    ///   reads the default branch's list, so a copy of an entry there would
    ///   serve no reader. A hit through a selector the base alone lists
    ///   stores them, which is how a pull request stacked on this one finds
    ///   the selector, and so does a push through one that its merge queue
    ///   alone listed.
    /// - A list names the selector, and a lookup wouldn't reach it: it sits
    ///   past the candidates a lookup tries, or the remote cache no longer
    ///   has it. The new entry is the lineage's newest, so the next lookup
    ///   tries it first.
    /// - The own lineage's newest entry for the selector is half the
    ///   retention old. The server doesn't extend retention on reads, and an
    ///   entry that expired before the results it leads to would cost a hit.
    ///
    /// An index entry carries a small selector, and the record of a larger
    /// one goes with every entry that names it, so no entry names a selector
    /// that expires before it.
    ///
    /// A run without a view, whose index reads failed, stores them.
    pub(super) fn stores(view: Option<&Self>, selector: &Digest, now: i64) -> bool {
        let Some(view) = view else {
            return true;
        };
        let half_retention = i64::try_from(RETENTION.as_secs() / 2).unwrap_or(i64::MAX);
        let own = view.own.get(selector);
        // The time comes from the remote cache, so the subtraction mustn't
        // overflow on a value no run would store.
        let stale = own.is_some_and(|created| now.saturating_sub(*created) > half_retention);
        let listed = own.is_some() || view.default_branch.contains(selector);
        stale || !listed || !view.reachable.contains(selector)
    }
}

/// A record to store, with its key.
type KeyedRecord = (Digest, Arc<[u8]>);

/// The manifest a run will store for one lineage in one remote cache.
#[derive(Debug)]
struct PendingManifest {
    endpoint: Arc<RemoteEndpoint>,
    lineage: Str,
    tasks: Vec<ManifestTask>,
    /// Whether the run stores a result: one that a task built, or one that
    /// a hit endorses. A run that stores none added no state to the remote
    /// cache, so it stores no manifest: a later miss is explained against
    /// the newest run that did.
    stores_result: bool,
    /// Set when one of the run's stores fails: the remote cache rejects the
    /// run's writes or is down, and would answer the manifest the same way.
    store_failed: Arc<AtomicBool>,
}

/// What a run's manifests will list, and the manifests it fetched.
#[derive(Debug, Default)]
pub(super) struct RunManifests {
    /// The manifests this run will store.
    pending: Mutex<Vec<PendingManifest>>,
    /// The manifests of each lineage, fetched once per run.
    lists: Mutex<Vec<(Arc<RemoteEndpoint>, Str, FetchedManifests)>>,
    /// The fetches of `lists` that may still be running.
    fetches: Mutex<Vec<AbortHandle>>,
}

type FetchedManifests = Arc<OnceCell<Arc<[Manifest]>>>;

impl RunManifests {
    /// List `task` in the manifest that the run stores for `lineage`.
    /// `stores_result` says that the run stores the task's result: the task
    /// ran, or its hit endorses the result. Returns the flag to set when a
    /// store of the task fails.
    fn add(
        &self,
        endpoint: &Arc<RemoteEndpoint>,
        lineage: &Str,
        task: ManifestTask,
        stores_result: bool,
    ) -> Arc<AtomicBool> {
        let mut pending = self.pending.lock().unwrap_or_else(PoisonError::into_inner);
        let manifest = pending.iter_mut().find(|manifest| {
            Arc::ptr_eq(&manifest.endpoint, endpoint) && manifest.lineage == *lineage
        });
        if let Some(manifest) = manifest {
            manifest.tasks.push(task);
            manifest.stores_result |= stores_result;
            return Arc::clone(&manifest.store_failed);
        }
        let store_failed = Arc::default();
        pending.push(PendingManifest {
            endpoint: Arc::clone(endpoint),
            lineage: lineage.clone(),
            tasks: vec![task],
            stores_result,
            store_failed: Arc::clone(&store_failed),
        });
        store_failed
    }

    /// Where the run keeps the manifests of `lineage` in `endpoint`, once
    /// fetched, and whether the run asks for them for the first time.
    fn fetched(&self, endpoint: &Arc<RemoteEndpoint>, lineage: &Str) -> (FetchedManifests, bool) {
        let mut lists = self.lists.lock().unwrap_or_else(PoisonError::into_inner);
        let known = lists
            .iter()
            .find(|(target, name, _)| Arc::ptr_eq(target, endpoint) && name == lineage)
            .map(|(_, _, fetched)| Arc::clone(fetched));
        if let Some(known) = known {
            return (known, false);
        }
        let fetched = FetchedManifests::default();
        lists.push((Arc::clone(endpoint), lineage.clone(), Arc::clone(&fetched)));
        drop(lists);
        (fetched, true)
    }

    /// Fetch the manifests of `lineage` into `fetched`, in a task of its own.
    /// A task that stops waiting for its miss reason leaves the fetch
    /// running, so the run fetches a lineage's manifests once and its later
    /// misses find them.
    fn fetch(
        &self,
        fetched: FetchedManifests,
        endpoint: &Arc<RemoteEndpoint>,
        lineage: &Str,
        accept: &[Accept],
        cancel_token: &CancellationToken,
    ) -> JoinHandle<Arc<[Manifest]>> {
        let (endpoint, lineage, cancel_token) =
            (Arc::clone(endpoint), lineage.clone(), cancel_token.clone());
        let accept = accept.to_vec();
        let task = tokio::spawn(async move {
            let manifests = fetched.get_or_init(|| async {
                let entries = endpoint
                    .fetch(&model::manifest_key(&lineage), &accept, &cancel_token)
                    .await
                    .inspect_err(|err| tracing::debug!(?err, "failed to fetch the run manifests"))
                    .unwrap_or_default();
                entries
                    .iter()
                    .filter_map(|entry| remote::decompress_record::<Manifest>(&entry.value).ok())
                    .collect()
            });
            Arc::clone(manifests.await)
        });
        let mut running = self.fetches.lock().unwrap_or_else(PoisonError::into_inner);
        running.retain(|fetch| !fetch.is_finished());
        running.push(task.abort_handle());
        drop(running);
        task
    }

    /// Start fetching the manifests of each of `lineages` that the run
    /// hasn't asked for yet, all at once.
    fn start(
        &self,
        endpoint: &Arc<RemoteEndpoint>,
        lineages: &[Str],
        accept: &[Accept],
        cancel_token: &CancellationToken,
    ) {
        for lineage in lineages {
            let (fetched, first) = self.fetched(endpoint, lineage);
            if first {
                drop(self.fetch(fetched, endpoint, lineage, accept, cancel_token));
            }
        }
    }

    /// The manifests of `lineage` in the partitions `accept` names, newest
    /// first within a partition. Empty when none is stored or the
    /// fetch failed. They are in memory once a fetch has ended, and a fetch
    /// that is under way is waited for.
    async fn of(
        &self,
        endpoint: &Arc<RemoteEndpoint>,
        lineage: &Str,
        accept: &[Accept],
        cancel_token: &CancellationToken,
    ) -> Arc<[Manifest]> {
        let (fetched, _) = self.fetched(endpoint, lineage);
        if let Some(manifests) = fetched.get() {
            return Arc::clone(manifests);
        }
        self.fetch(fetched, endpoint, lineage, accept, cancel_token).await.unwrap_or_default()
    }

    /// Stop the fetches still running.
    fn stop(&self) {
        let fetches = mem::take(&mut *self.fetches.lock().unwrap_or_else(PoisonError::into_inner));
        for fetch in fetches {
            fetch.abort();
        }
    }
}

/// The miss reasons still being looked up when their tasks started.
#[derive(Debug, Default)]
pub(super) struct LateReasons(Mutex<JoinSet<()>>);

impl LateReasons {
    /// Go on with `explanation` in the background, in the current span. The
    /// reason it finds, if any, is set in the returned slot.
    fn spawn(
        &self,
        explanation: impl Future<Output = Option<CacheMiss>> + Send + 'static,
    ) -> LateMissReason {
        let late = LateMissReason::default();
        let slot = late.clone();
        let explain = async move {
            if let Some(reason) = explanation.await {
                slot.set(reason);
            }
        };
        self.0.lock().unwrap_or_else(PoisonError::into_inner).spawn(explain.in_current_span());
        late
    }

    /// The explanations that may still be running. Dropping them stops them.
    fn take(&self) -> JoinSet<()> {
        mem::take(&mut *self.0.lock().unwrap_or_else(PoisonError::into_inner))
    }

    /// Wait for the explanations still running, up to `limit` for all of
    /// them together, or until `interrupt_token` is cancelled. Those that
    /// haven't ended by then are stopped.
    async fn finish(&self, limit: Option<Duration>, interrupt_token: &CancellationToken) {
        let mut running = self.take();
        if running.is_empty() {
            return;
        }
        let (start, explanations) = (Instant::now(), running.len());
        let all = async { while running.join_next().await.is_some() {} };
        let ended = interrupt_token.run_until_cancelled(within(limit, all)).await.flatten();
        tracing::debug!(
            explanations,
            in_time = ended.is_some(),
            elapsed = ?start.elapsed(),
            "waited for the late miss reasons"
        );
    }
}

/// The result entries stored for one candidate in the partitions the run
/// accepts, `protected` ones first.
struct Probe {
    candidate: Computed,
    entries: Result<Vec<Entry>, ReadError>,
}

/// Fetch the results stored for each of `candidates` in the partitions
/// `accept` names, in parallel: one request per candidate. The probes come
/// back in the order a hit is picked in, by candidate.
async fn probe(
    endpoint: &RemoteEndpoint,
    candidates: &[Computed],
    accept: &[Accept],
    cancel_token: &CancellationToken,
) -> Vec<Probe> {
    join_all(candidates.iter().map(|candidate| async move {
        let key = model::result_key(&candidate.strong);
        let entries = endpoint.fetch(&key, accept, cancel_token).await;
        Probe { candidate: candidate.clone(), entries }
    }))
    .await
}

/// A remote result that matches the workspace. It's a hit once its blob, if
/// any, is downloaded.
struct Found {
    value: CacheEntryValue,
    blob_id: Option<Str>,
    /// With `vp run -vv`, what the result depends on.
    baseline: Option<Arc<BaselineDetails>>,
    used: Used,
    /// The compressed selector the result was found through.
    selector: Arc<[u8]>,
    /// The entry as fetched, if the run stores it again in its own
    /// partition.
    endorsement: Option<Endorsement>,
}

/// A remote result that a run stores again in its own partition, under the
/// same key (see [`RunScope::endorses`]): the entry as its fetch returned
/// it. The run checked it against the workspace as it checks every hit.
#[derive(Debug, Clone)]
pub(super) struct Endorsement {
    /// The value's bytes.
    value: Arc<[u8]>,
    /// The ID of the result's blob, which the new entry shares in place of
    /// an upload.
    blob_id: Option<Str>,
}

/// The first of `probes`' entries that matches the workspace, in the order
/// the server returned them within a probe. An entry that doesn't, or a
/// probe that failed, sets
/// `miss` unless an earlier one did.
fn check_probes(
    lookup: &Lookup,
    dir: &AbsolutePath,
    probes: Vec<Probe>,
    miss: &mut Option<CacheMiss>,
) -> Option<Found> {
    for Probe { candidate, entries } in probes {
        let entries = match entries {
            Ok(entries) => entries,
            Err(err) => {
                miss.get_or_insert_with(|| err.into_miss());
                continue;
            }
        };
        for entry in entries {
            match check_result(lookup, dir, &candidate, entry) {
                Ok(found) => return Some(found),
                Err(reason) => {
                    miss.get_or_insert(reason);
                }
            }
        }
    }
    None
}

/// Check one result entry found under the strong fingerprint of `candidate`.
/// It must decode, have a blob exactly when it has an archive, be the value
/// its key names, and pass its checks: the envs its tools asked for have the
/// values they have now, and its self-written paths match the workspace. An
/// entry that can't be checked is a read failure, so a remote entry never
/// fails the task. The result keeps the class of the partition the server
/// states for the entry.
fn check_result(
    lookup: &Lookup,
    dir: &AbsolutePath,
    candidate: &Computed,
    Entry { value: bytes, blob_id, class }: Entry,
) -> Result<Found, CacheMiss> {
    let trust = TrustClass::of_remote(class.as_ref());
    let value = decode_value(&bytes).map_err(|err| ReadError::CorruptValue(err).into_miss())?;
    if value.output_archive.is_some() != blob_id.is_some() {
        return Err(ReadError::MismatchedBlob.into_miss());
    }
    // A writer can store any value under a key, in the partition of its own
    // class. One whose recorded inputs give another fingerprint isn't a
    // result for this state.
    let fingerprint = &value.post_run_fingerprint;
    let recorded =
        model::recorded_strong_fingerprint(&lookup.pre_run, &candidate.digest, fingerprint)
            .map_err(|err| ReadError::Encode(err).into_miss())?;
    if recorded != candidate.strong {
        return Err(ReadError::MismatchedKey.into_miss());
    }
    let envs = model::envs_digest(fingerprint).map_err(|err| ReadError::Encode(err).into_miss())?;
    // The key covers the files matching the input globs, so the run that
    // stored the result matched the ones this workspace holds.
    let value = value.into_value(BTreeMap::clone(&lookup.validation.globbed_inputs));
    let describe = |value: &CacheEntryValue| {
        ExecutionCache::describe(
            lookup.validation.file_check,
            &lookup.key,
            value,
            CacheHitSource::Remote,
            dir,
        )
    };
    match lookup.check(&value) {
        Ok(checked) if checked.changes.is_empty() => {
            let baseline = describe(&value);
            let used = Used {
                weak: lookup.weak,
                selector: candidate.digest,
                trust,
                strong: candidate.strong,
                envs,
            };
            let endorsement = lookup
                .scope
                .endorses(class.as_ref())
                .then(|| Endorsement { value: bytes.into(), blob_id: blob_id.clone() });
            let selector = Arc::clone(&candidate.selector);
            Ok(Found { value, blob_id, baseline, used, selector, endorsement })
        }
        Ok(checked) => {
            let baseline = describe(&value);
            Err(CacheMiss::Changed(Comparison::of_value(&value, checked).with_baseline(baseline)))
        }
        Err(err) => Err(ReadError::Validate(err).into_miss()),
    }
}

/// The selectors a lookup tries of those `lists` name, each once, without
/// those in `known`: at most [`MAX_CANDIDATES`].
///
/// The lineages take turns, in the order of `lists`, and each gives its
/// newest entry that isn't a candidate yet. A lineage so keeps its turns
/// however many newer entries another one lists: sorted by time across the
/// lineages, eight new selectors of the default branch would leave no place
/// for the one a pull request's own branch lists.
fn listed_selectors(lists: &[LineageList], known: &[Computed]) -> Vec<Digest> {
    let mut queues: Vec<_> = lists
        .iter()
        .map(|(_, entries)| {
            let mut entries: Vec<&ListedEntry> = entries.iter().collect();
            entries.sort_by_key(|entry| std::cmp::Reverse(entry.created));
            entries.into_iter()
        })
        .collect();
    let mut selectors: Vec<Digest> = Vec::new();
    let mut gave = true;
    while gave {
        gave = false;
        for queue in &mut queues {
            if selectors.len() == MAX_CANDIDATES {
                return selectors;
            }
            let next = queue.find(|entry| {
                !selectors.contains(&entry.selector)
                    && !known.iter().any(|known| known.digest == entry.selector)
            });
            if let Some(entry) = next {
                selectors.push(entry.selector);
                gave = true;
            }
        }
    }
    selectors
}

/// The compressed forms that `lists` carry of the selector `digest`: from
/// each list, its first entry that names the selector and carries it. A list
/// has its `protected` entries first, so what such a writer stored is tried
/// before another's.
fn carried_selectors(lists: &[LineageList], digest: &Digest) -> Vec<Vec<u8>> {
    let mut carried: Vec<Vec<u8>> = Vec::new();
    for (_, entries) in lists {
        let inline = entries
            .iter()
            .filter(|entry| entry.selector == *digest)
            .find_map(|entry| entry.inline.as_ref());
        if let Some(inline) = inline
            && !carried.contains(inline)
        {
            carried.push(inline.clone());
        }
    }
    carried
}

/// A selector the remote index names, with its compressed form.
struct Listed {
    digest: Digest,
    /// The forms to try, in order: the one the local store has, the ones the
    /// lists carry, or the ones under the selector's own key.
    forms: Vec<Vec<u8>>,
    /// From the remote cache, so not yet checked against its digest.
    remote: bool,
}

/// The first of `forms` that decodes, with the selector it holds. A form
/// from the remote cache also has to hold the selector that `digest` names:
/// any writer of the run's classes stores under a key or in a list.
fn named_selector(
    digest: &Digest,
    forms: Vec<Vec<u8>>,
    remote: bool,
) -> Option<(Vec<u8>, Selector)> {
    forms.into_iter().find_map(|form| {
        let selector = remote::decompress_record::<Selector>(&form).ok()?;
        let named = !remote || model::selector_digest(&selector).ok().as_ref() == Some(digest);
        named.then_some((form, selector))
    })
}

/// Decode `listed` and compute the strong fingerprint each gives in the
/// current workspace. A real run keeps each in the local store, so a later
/// lookup tries it without fetching it. A selector that doesn't decode, has
/// another digest than its key names, names a path outside the workspace, or
/// can't be observed is skipped and not kept: a lookup of the local store
/// fails on a selector it can't observe.
///
/// The second list holds the selectors that no form from the remote cache
/// decodes to. The remote cache has none of them to give, as if their
/// records were gone.
fn compute_listed(
    store: &LocalStore,
    lookup: &Lookup,
    listed: Vec<Listed>,
) -> (Vec<Computed>, Vec<Digest>) {
    let mut computed = Vec::with_capacity(listed.len());
    let mut unusable = Vec::new();
    for Listed { digest, forms, remote } in listed {
        let Some((selector_bytes, selector)) = named_selector(&digest, forms, remote) else {
            tracing::debug!(%digest, remote, "no form of a selector decodes to it");
            if remote {
                unusable.push(digest);
            }
            continue;
        };
        if remote && !selector.is_confined() {
            tracing::debug!(%digest, "a selector names a path outside the workspace");
            continue;
        }
        let strong = match lookup.strong(&digest, &selector) {
            Ok(strong) => strong,
            Err(err) => {
                tracing::debug!(?err, "failed to observe a listed selector");
                continue;
            }
        };
        if lookup.run_kind == RunKind::Real
            && let Err(err) =
                store.record_selector(&lookup.weak, &digest, &selector_bytes, store::now())
        {
            tracing::debug!(?err, "failed to keep a fetched selector");
        }
        computed.push(Computed { digest, selector: selector_bytes.into(), strong });
    }
    (computed, unusable)
}

/// What explains a miss from the run manifests. It owns what it reads, so it
/// can go on in the background once its task has started.
struct Explanation {
    manifests: Arc<RunManifests>,
    store: Arc<LocalStore>,
    finish_order: Arc<FinishOrder>,
    endpoint: Arc<RemoteEndpoint>,
    lookup: Arc<Lookup>,
    /// The strong fingerprints whose results the lookup fetched.
    tried: Vec<Digest>,
    cancel_token: CancellationToken,
}

impl Explanation {
    /// Why a lookup that found no result anywhere misses, from the newest
    /// run manifest of its lineages that lists the task: its own branch's,
    /// then its base's, then the default branch's. `None` when no manifest
    /// gives a reason: the miss then has no entry to compare with.
    ///
    /// The manifest's weak-fingerprint fields are compared first. When they
    /// match, the pre-run fingerprints are: another one says that the files
    /// matching the input globs changed, and no record names them. When
    /// those match too, that run's result is fetched and compared with the
    /// workspace, unless the lookup already fetched the results of its
    /// strong fingerprint, one of `tried`, and found none to compare with.
    async fn reason(self) -> Option<CacheMiss> {
        let Self { manifests, store, finish_order, endpoint, lookup, tried, cancel_token } = self;
        let accept = lookup.scope.accepted_remote().to_vec();
        for lineage in lookup.scope.read_lineages() {
            let manifests = manifests.of(&endpoint, &lineage, &accept, &cancel_token).await;
            let Some(task) = manifests
                .iter()
                .find_map(|manifest| manifest.tasks.iter().find(|task| task.task == lookup.task))
            else {
                continue;
            };
            if task.key != lookup.key_bytes {
                let old_key: CacheEntryKey = deserialize_cache(&task.key).ok()?;
                return Some(CacheMiss::Changed(Comparison::of_key(&old_key, &lookup.key)));
            }
            if task.pre_run != lookup.pre_run {
                return Some(CacheMiss::Changed(Comparison::of_input_files()));
            }
            if tried.contains(&task.strong) {
                return None;
            }
            let key = model::result_key(&task.strong);
            let entries = endpoint.fetch(&key, &accept, &cancel_token).await.ok()?;
            let compare = move || {
                let value = entries.iter().find_map(|entry| decode_value(&entry.value).ok())?;
                // The pre-run fingerprints match, so that run matched the
                // files this workspace holds under the input globs.
                let globbed_inputs = BTreeMap::clone(&lookup.validation.globbed_inputs);
                let value = value.into_value(globbed_inputs);
                let checked = lookup.validate(&value).ok()?;
                if checked.changes.is_empty() {
                    return None;
                }
                let baseline = ExecutionCache::describe(
                    lookup.validation.file_check,
                    &lookup.key,
                    &value,
                    CacheHitSource::Remote,
                    store.dir(),
                );
                Some(CacheMiss::Changed(
                    Comparison::of_value(&value, checked).with_baseline(baseline),
                ))
            };
            return run_off_thread(&finish_order, &cancel_token, compare, rayon::spawn_fifo)
                .await
                .flatten();
        }
        None
    }
}

impl ExecutionCache {
    /// The remote phase of a lookup, in the remote cache that `remote_config`
    /// configures. `computed` holds the selectors the local phase tried: for
    /// a task without inference the empty one, which is all its lookup
    /// probes.
    ///
    /// A result that matches is a hit once its output archive is downloaded
    /// into the local store and it is checked against the workspace. A dry
    /// run checks it without the archive (see
    /// [`Self::hit_without_download`]). A failed read, or a
    /// result that can't be checked, is a miss, so the remote cache never
    /// fails the task. When nothing matches and this worktree has no run of
    /// its own to compare with (`explain`), the miss's reason comes from the
    /// run manifests of the lookup's lineages, which the lookup starts
    /// fetching with its first requests (see [`Self::explain_remote`]).
    pub(super) async fn try_hit_remote(
        &self,
        remote_config: &ResolvedRemoteCacheConfig,
        lookup: &Arc<Lookup>,
        computed: Vec<Computed>,
        explain: bool,
        cancel_token: &CancellationToken,
    ) -> Result<CacheHit, Missed> {
        let endpoint = self
            .remote_clients
            .endpoint(remote_config)
            .map_err(|err| ReadError::Fetch(err).into_miss())?;
        let accept = lookup.scope.accepted_remote();
        let mut miss = None;
        let wait = ReasonWait::of(lookup.run_kind, self.has_env(AWAIT_MISS_REASON_ENV));

        // A task without inference has the empty selector, which the local
        // phase computed. Its results need no index to find, and a run
        // stores none for it. Any other task reads the index of each of its
        // lineages while it probes what the local phase computed.
        let lineages: Vec<Str> =
            if lookup.includes_auto { lookup.scope.read_lineages() } else { Vec::new() };
        let index_keys: Vec<Digest> =
            lineages.iter().map(|lineage| model::index_key(lineage, &lookup.weak)).collect();
        let fetch_index =
            join_all(index_keys.iter().map(|key| endpoint.fetch(key, accept, cancel_token)));
        let probes = probe(&endpoint, &computed, accept, cancel_token);
        // The manifests that would explain a miss go out with these
        // requests, all lineages at once, so a lookup that takes longer than
        // they do ends with its reason in memory. They start once the
        // lookup's own requests have: a run's first fetch goes alone (see
        // `vt_remote_cache::Client::fetch`), and a manifest in its place
        // would hold the lookup up.
        let fetch_manifests = async {
            if explain && wait != ReasonWait::Unlimited {
                let lineages = lookup.scope.read_lineages();
                self.manifests.start(&endpoint, &lineages, accept, cancel_token);
            }
        };
        let (index, probes, ()) = join3(fetch_index, probes, fetch_manifests).await;
        // The strong fingerprints whose results the lookup has fetched.
        let mut tried: Vec<Digest> = computed.iter().map(|known| known.strong).collect();
        let mut found = self.check(lookup, probes, &mut miss, cancel_token).await?;
        let mut lists = Vec::with_capacity(lineages.len());
        let mut index_read = lookup.includes_auto;
        for (lineage, entries) in lineages.into_iter().zip(index) {
            match entries {
                Ok(entries) => lists.push((lineage, IndexEntry::decode_all(&entries))),
                Err(err) => {
                    index_read = false;
                    miss.get_or_insert_with(|| err.into_miss());
                }
            }
        }
        // The selectors the lists name that the remote cache has no usable
        // form of.
        let mut missing = Vec::new();
        if found.is_none() {
            let listed;
            (listed, missing) =
                self.listed(&endpoint, &lists, &computed, accept, &mut miss, cancel_token).await;
            if !listed.is_empty() {
                let (store, shared) = (Arc::clone(&self.store), Arc::clone(lookup));
                let (computed, unusable) = self
                    .run_off_thread(cancel_token, move || compute_listed(&store, &shared, listed))
                    .await
                    .ok_or_else(|| ReadError::Cancelled.into_miss())?;
                missing.extend(unusable);
                tried.extend(computed.iter().map(|listed| listed.strong));
                let probes = probe(&endpoint, &computed, accept, cancel_token).await;
                found = self.check(lookup, probes, &mut miss, cancel_token).await?;
            }
        }
        if cancel_token.is_cancelled() {
            return Err(ReadError::Cancelled.into_miss().into());
        }
        // A list that couldn't be read says nothing about what it names, so
        // the run then stores as if it had read none.
        let view = index_read.then(|| Arc::new(RemoteView::new(&lookup.scope, &lists, &missing)));
        if let Some(view) = &view {
            self.views
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(lookup.weak, Arc::clone(view));
        }
        let Some(Found { value, blob_id, baseline, used, selector, endorsement }) = found else {
            return Err(match miss {
                Some(miss) => miss.into(),
                None if explain => {
                    self.explain_remote(wait, endpoint, lookup, tried, cancel_token).await
                }
                None => CacheMiss::NotFound.into(),
            });
        };
        let located = Located { used, pre_run: lookup.pre_run, selector, view, endorsement };
        // A dry run downloads no archive. A result has an archive exactly
        // when it has a blob to download, so the dry run knows whether the
        // result has files to restore, and checks it against the workspace
        // without the names of those files.
        if lookup.run_kind == RunKind::Dry {
            return self.hit_without_download(lookup, value, baseline, located, cancel_token).await;
        }

        self.hit_in_tree(&endpoint, lookup, value, blob_id, baseline, located, cancel_token).await
    }

    /// The hit of a dry run on the remote result `value`, whose archive
    /// stays in the remote cache: check the result against the workspace as
    /// a real run does once the archive is here (see
    /// [`Lookup::refused_in_tree`]), with the files that the dry run knows
    /// the archive to hold. A result without an archive holds none. The
    /// files of any other archive are unknown, and a check that asks for
    /// them gets none.
    ///
    /// The files of an archive only settle more of what the checks look at.
    /// So a result that passes without them is a hit in a real run too, and
    /// a result that is refused though no check asked for them, or that has
    /// no archive, misses there as it does here. A result that is refused
    /// by a check that asked for them is a hit that carries the refusal
    /// (see [`CacheHit::unchecked`]): the real run takes the result or runs
    /// the task, by the files of the archive.
    async fn hit_without_download(
        &self,
        lookup: &Arc<Lookup>,
        value: CacheEntryValue,
        baseline: Option<Arc<BaselineDetails>>,
        located: Located,
        cancel_token: &CancellationToken,
    ) -> Result<CacheHit, Missed> {
        let (store, worktree, shared) =
            (Arc::clone(&self.store), self.worktree.clone(), Arc::clone(lookup));
        let envs = located.used.envs;
        let work = move || {
            let archive = ArchiveFiles::not_downloaded(&value);
            let refused = shared.refused_in_tree(&store, &worktree, &envs, &value, &archive);
            let removes_outputs = refused.is_none()
                && shared.removes_outputs(&store, &worktree, &envs, &value, &archive);
            (refused, archive.asked_without_archive(), removes_outputs, value)
        };
        let (refused, needs_archive, removes_outputs, value) = self
            .run_off_thread(cancel_token, work)
            .await
            .ok_or_else(|| ReadError::Cancelled.into_miss())?;
        let unchecked = match refused {
            Some(refused) if needs_archive => Some(refused.with_baseline(baseline.clone())),
            Some(refused) => {
                return Err(CacheMiss::Changed(refused.with_baseline(baseline)).into());
            }
            None => None,
        };
        Ok(CacheHit {
            value,
            source: CacheHitSource::Remote,
            baseline,
            located,
            archive_files: None,
            removes_outputs,
            unchecked,
        })
    }

    /// The hit of a real run on the remote result `value`, which has outputs
    /// if it has the blob `blob_id`: download the archive, then check the
    /// result against the workspace as a local lookup does.
    #[expect(clippy::too_many_arguments, reason = "what one remote hit is made of")]
    async fn hit_in_tree(
        &self,
        endpoint: &Arc<RemoteEndpoint>,
        lookup: &Arc<Lookup>,
        mut value: CacheEntryValue,
        blob_id: Option<Str>,
        mut baseline: Option<Arc<BaselineDetails>>,
        located: Located,
        cancel_token: &CancellationToken,
    ) -> Result<CacheHit, Missed> {
        let used = &located.used;
        let archive_path = if let Some(blob_id) = blob_id {
            let name = model::archive_name(&used.trust, &used.strong, &used.envs);
            let path = self.store.dir().join(name.as_str());
            endpoint
                .download_archive(&blob_id, &path, cancel_token)
                .await
                .map_err(ReadError::into_miss)?;
            value.output_archive = Some(name);
            Some(path)
        } else {
            None
        };
        // With the archive here, the lookup can tell whether the result
        // covers the state that the task's tools keep in the workspace, and
        // whether it writes next to an output of another configuration that
        // its run tells nothing about. If not the task runs, and its result
        // takes the archive's place in the local store.
        let (refused, archive_files);
        (refused, value, archive_files) =
            self.refused_in_tree(lookup, used.envs, value, cancel_token).await?;
        if let Some(refused) = refused {
            return Err(CacheMiss::Changed(refused.with_baseline(baseline)).into());
        }
        // Now that the archive is here, `-vv` lists its files, as for a
        // local hit. If the run is cancelled meanwhile, it isn't reported.
        if let Some(archive_path) = archive_path
            && let Some(details) = baseline.take()
        {
            let outputs = self
                .run_off_thread(cancel_token, move || list_outputs(&archive_path))
                .await
                .flatten();
            baseline =
                Some(Arc::new(BaselineDetails { outputs, ..BaselineDetails::clone(&details) }));
        }
        Ok(CacheHit {
            value,
            source: CacheHitSource::Remote,
            baseline,
            located,
            archive_files,
            removes_outputs: false,
            unchecked: None,
        })
    }

    /// [`Lookup::refused_in_tree`] for `value`, a result of the
    /// configuration that `envs` names whose archive is in the store, off
    /// the scheduler's thread. Returns `value` with the answer, and with
    /// the files of its archive if the check listed them.
    async fn refused_in_tree(
        &self,
        lookup: &Arc<Lookup>,
        envs: Digest,
        value: CacheEntryValue,
        cancel_token: &CancellationToken,
    ) -> Result<(Option<Comparison>, CacheEntryValue, Option<Vec<RelativePathBuf>>), Missed> {
        let (store, worktree, shared) =
            (Arc::clone(&self.store), self.worktree.clone(), Arc::clone(lookup));
        let work = move || {
            let archive = ArchiveFiles::of(store.dir(), &value);
            let refused = shared.refused_in_tree(&store, &worktree, &envs, &value, &archive);
            (refused, value, archive.into_listed())
        };
        self.run_off_thread(cancel_token, work)
            .await
            .ok_or_else(|| ReadError::Cancelled.into_miss().into())
    }

    /// Check `probes` off the scheduler's thread, as [`check_probes`] does.
    async fn check(
        &self,
        lookup: &Arc<Lookup>,
        probes: Vec<Probe>,
        miss: &mut Option<CacheMiss>,
        cancel_token: &CancellationToken,
    ) -> Result<Option<Found>, CacheMiss> {
        if probes.iter().all(|probe| matches!(&probe.entries, Ok(entries) if entries.is_empty())) {
            return Ok(None);
        }
        let (store, lookup) = (Arc::clone(&self.store), Arc::clone(lookup));
        let (found, reason) = self
            .run_off_thread(cancel_token, move || {
                let mut reason = None;
                let found = check_probes(&lookup, store.dir(), probes, &mut reason);
                (found, reason)
            })
            .await
            .ok_or_else(|| ReadError::Cancelled.into_miss())?;
        if let Some(reason) = reason {
            miss.get_or_insert(reason);
        }
        Ok(found)
    }

    /// The selectors that `lists` name and the local phase didn't try, each
    /// with its compressed form: from the local store, or else from the
    /// entries that carry it, or else fetched from its own record, in
    /// parallel. The second list holds those the remote cache has no record
    /// of, which expired before the entry that names them or were never
    /// stored.
    async fn listed(
        &self,
        endpoint: &RemoteEndpoint,
        lists: &[LineageList],
        known: &[Computed],
        accept: &[Accept],
        miss: &mut Option<CacheMiss>,
        cancel_token: &CancellationToken,
    ) -> (Vec<Listed>, Vec<Digest>) {
        let fetches = listed_selectors(lists, known).into_iter().map(|digest| async move {
            // A read that fails here only costs a fetch.
            if let Ok(Some(selector)) = self.store.selector(&digest) {
                return Ok(Ok(Listed { digest, forms: vec![selector], remote: false }));
            }
            let carried = carried_selectors(lists, &digest);
            if !carried.is_empty() {
                return Ok(Ok(Listed { digest, forms: carried, remote: true }));
            }
            let entries =
                endpoint.fetch(&model::selector_key(&digest), accept, cancel_token).await?;
            // The entries of a selector's key should all hold that selector.
            let forms: Vec<_> = entries.into_iter().map(|entry| entry.value).collect();
            Ok(if forms.is_empty() {
                Err(digest)
            } else {
                Ok(Listed { digest, forms, remote: true })
            })
        });
        let (mut listed, mut missing) = (Vec::new(), Vec::new());
        for fetched in join_all(fetches).await {
            match fetched {
                Ok(Ok(selector)) => listed.push(selector),
                Ok(Err(digest)) => missing.push(digest),
                Err(err) => {
                    miss.get_or_insert_with(|| ReadError::into_miss(err));
                }
            }
        }
        (listed, missing)
    }

    /// Whether the env `name` is set.
    fn has_env(&self, name: &str) -> bool {
        self.envs.contains_key(EnvName::from_ref(OsStr::new(name)))
    }

    /// The miss of a lookup that found no result anywhere, with the reason
    /// that the run manifests give (see [`Explanation::reason`]) as far as
    /// `wait` lets the task wait for it.
    ///
    /// A real run's task doesn't wait. The explanation is polled once, which
    /// ends it when the manifests it reads are in memory and name no result
    /// to fetch. Otherwise the task starts with a miss that has no entry to
    /// compare with, and the explanation goes on in the background, to
    /// [`Missed::late_reason`], until
    /// [`Self::wait_for_late_miss_reasons`] ends it.
    async fn explain_remote(
        &self,
        wait: ReasonWait,
        endpoint: Arc<RemoteEndpoint>,
        lookup: &Arc<Lookup>,
        tried: Vec<Digest>,
        cancel_token: &CancellationToken,
    ) -> Missed {
        let explanation = Explanation {
            manifests: Arc::clone(&self.manifests),
            store: Arc::clone(&self.store),
            finish_order: Arc::clone(&self.finish_order),
            endpoint,
            lookup: Arc::clone(lookup),
            tried,
            cancel_token: cancel_token.clone(),
        };
        match waited(wait, explanation.reason()).await {
            Ok(reason) => reason.unwrap_or(CacheMiss::NotFound).into(),
            Err(rest) if wait == ReasonWait::None => Missed {
                miss: CacheMiss::NotFound,
                late_reason: Some(self.late_reasons.spawn(rest)),
            },
            Err(_) => {
                tracing::debug!("the miss reason didn't arrive in time");
                CacheMiss::NotFound.into()
            }
        }
    }

    /// Wait for the miss reasons that were still being looked up when their
    /// tasks started (see [`Missed::late_reason`]): up to [`MANIFEST_WAIT`]
    /// for all of them together, or until `interrupt_token` is cancelled. A
    /// reason that hasn't arrived by then is dropped, and the requests still
    /// under way for it or for the run manifests stop.
    pub async fn wait_for_late_miss_reasons(&self, interrupt_token: &CancellationToken) {
        let limit = (!self.has_env(AWAIT_LATE_MISS_REASONS_ENV)).then_some(MANIFEST_WAIT);
        self.late_reasons.finish(limit, interrupt_token).await;
        self.manifests.stop();
    }

    /// Stop looking up miss reasons, for a run that shows none once its
    /// tasks are done.
    pub fn drop_late_miss_reasons(&self) {
        drop(self.late_reasons.take());
        self.manifests.stop();
    }

    /// Prepare to upload a result that was just recorded locally, with its
    /// output archive, to the remote cache that `remote_config` configures:
    /// get its client and encode the records. Nothing is sent until the
    /// returned future is polled, so an invalid endpoint or a result that
    /// doesn't encode fails here. The future owns everything the upload
    /// needs, so it can run in a spawned task.
    ///
    /// The result goes first, without the files that matched its input
    /// globs. An index entry follows when [`RemoteView::stores`] says a
    /// lookup of the lists wouldn't reach the selector, after the selector's
    /// own record when the entry doesn't carry it, so an index entry never
    /// names a selector or a state that isn't stored yet. `skip_index` leaves
    /// them out, for a task without inference: a lookup tries its one
    /// selector, the empty one, without an index.
    #[expect(clippy::too_many_arguments, reason = "everything one upload stores")]
    pub(super) fn prepare_upload(
        &self,
        remote_config: &ResolvedRemoteCacheConfig,
        scope: &RunScope,
        cache_value: CacheEntryValue,
        used: &Used,
        selector: &Arc<[u8]>,
        view: Option<&RemoteView>,
        skip_index: bool,
        manifest_task: ManifestTask,
    ) -> Result<impl Future<Output = Result<(), UploadError>> + Send + use<>, UploadError> {
        let endpoint = self.remote_clients.endpoint(remote_config)?;
        let archive =
            cache_value.output_archive.as_ref().map(|name| self.store.dir().join(name.as_str()));
        let value = encode_value(cache_value)?;
        let small = Self::index_stores(scope, used, selector, view, skip_index)?;
        tracing::debug!(
            value_bytes = value.len(),
            archive = archive.is_some(),
            small_stores = small.len(),
            "prepared a remote cache upload"
        );
        let store_failed =
            self.manifests.add(&endpoint, &scope.index_lineage(), manifest_task, true);
        let result_key = model::result_key(&used.strong);
        Ok(async move {
            let stored = async {
                let blob = archive.as_deref().map_or(StoreBlob::None, StoreBlob::File);
                endpoint.store(&result_key, &value, blob).await?;
                for (key, value) in small {
                    endpoint.store(&key, &value, StoreBlob::None).await?;
                }
                Ok(())
            }
            .await;
            if stored.is_err() {
                store_failed.store(true, Ordering::Relaxed);
            }
            stored
        })
    }

    /// The index entry to store for `used`, with its key, when
    /// [`RemoteView::stores`] says so. A selector that the entry doesn't
    /// carry goes first, under its own key.
    fn index_stores(
        scope: &RunScope,
        used: &Used,
        selector: &Arc<[u8]>,
        view: Option<&RemoteView>,
        skip_index: bool,
    ) -> Result<Vec<KeyedRecord>, UploadError> {
        let now = store::now();
        if skip_index || !RemoteView::stores(view, &used.selector, now) {
            return Ok(Vec::new());
        }
        let entry = IndexEntry::new(used.selector, selector, now);
        let lineage = scope.index_lineage();
        let mut records = Vec::with_capacity(2);
        if entry.inline.is_none() {
            records.push((model::selector_key(&used.selector), Arc::clone(selector)));
        }
        records.push((model::index_key(&lineage, &used.weak), entry.encode()?.into()));
        Ok(records)
    }

    /// What a run that writes to the remote cache does after a hit: list the
    /// task in the manifest that the run stores if it stores a result, and
    /// after a remote hit store, in the background:
    ///
    /// - The result again, in the run's own partition, if the hit endorses
    ///   it (see [`RunScope::endorses`]): the value as fetched, with the ID
    ///   of its blob in place of the archive. The next lookup of the run's
    ///   lineage, and of a pull request stacked on it, finds the copy.
    /// - The index entry that a lookup of its lineage wouldn't reach, with
    ///   the selector it names.
    ///
    /// The result goes first, as in [`Self::prepare_upload`]. A local hit
    /// read no remote record, so it stores none.
    pub(super) fn after_hit(
        &self,
        remote_config: &ResolvedRemoteCacheConfig,
        scope: &RunScope,
        located: &Located,
        skip_index: bool,
        manifest_task: ManifestTask,
    ) {
        let Ok(endpoint) = self.remote_clients.endpoint(remote_config) else {
            return;
        };
        let Located { used, selector, view, endorsement, .. } = located;
        let endorsement = endorsement.clone();
        let lineage = scope.index_lineage();
        let store_failed =
            self.manifests.add(&endpoint, &lineage, manifest_task, endorsement.is_some());
        // A hit without a view read no index: a local one, or a remote one
        // whose index reads failed.
        let small = view.as_deref().map_or_else(Vec::new, |view| {
            Self::index_stores(scope, used, selector, Some(view), skip_index)
                .inspect_err(|err| tracing::debug!(?err, "failed to encode an index entry"))
                .unwrap_or_default()
        });
        if endorsement.is_none() && small.is_empty() {
            return;
        }
        let result_key = model::result_key(&used.strong);
        let upload = async move {
            let stored = async {
                if let Some(Endorsement { value, blob_id }) = &endorsement {
                    let blob = blob_id.as_deref().map_or(StoreBlob::None, StoreBlob::Shared);
                    endpoint.store(&result_key, value, blob).await?;
                }
                for (key, value) in small {
                    endpoint.store(&key, &value, StoreBlob::None).await?;
                }
                Ok(())
            }
            .await;
            if let Err(err) = &stored {
                tracing::debug!(?err, "failed to store what a remote cache hit adds");
                store_failed.store(true, Ordering::Relaxed);
            }
            stored
        };
        // The task hit, so no summary line waits for this upload's error.
        self.uploads.spawn(upload, Arc::default());
    }

    /// Store one manifest per remote cache and lineage in which this run
    /// stored a result, one that a task built or one that a hit endorsed,
    /// listing the tasks it ran or hit. Call it once the run's other stores
    /// are done: a manifest goes to a remote cache that took them. The run
    /// waits for the manifests up to [`MANIFEST_STORE_WAIT`], or until
    /// `interrupt_token` is cancelled, and a manifest that isn't stored by
    /// then is dropped.
    pub(super) async fn store_manifests(&self, interrupt_token: &CancellationToken) {
        let pending = std::mem::take(
            &mut *self.manifests.pending.lock().unwrap_or_else(PoisonError::into_inner),
        );
        if interrupt_token.is_cancelled() {
            return;
        }
        let stores = pending.into_iter().filter_map(|manifest| {
            let PendingManifest { endpoint, lineage, tasks, stores_result, store_failed } =
                manifest;
            if !stores_result || store_failed.load(Ordering::Relaxed) {
                return None;
            }
            // A manifest past the size limit isn't stored. That loses the
            // reason for a later miss, and no hit.
            let value = remote::compress_record(&Manifest { created: store::now(), tasks })
                .inspect_err(|err| tracing::debug!(?err, "failed to encode the run manifest"))
                .ok()?;
            let key = model::manifest_key(&lineage);
            Some(async move {
                if let Err(err) = endpoint.store(&key, &value, StoreBlob::None).await {
                    tracing::debug!(?err, "failed to store the run manifest");
                }
            })
        });
        let stores: Vec<_> = stores.collect();
        if stores.is_empty() {
            return;
        }
        let in_time = tokio::time::timeout(MANIFEST_STORE_WAIT, join_all(stores));
        if !matches!(interrupt_token.run_until_cancelled(in_time).await, Some(Ok(_))) {
            tracing::debug!("the run manifests weren't stored in time");
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;

    use tokio::sync::oneshot;
    use vt_graph::config::CacheSharingConfig;
    use vt_remote_cache::Partition;

    use super::*;
    use crate::session::{cache::scope::GithubRun, execute::selector::PathSelector};

    fn digest(byte: u8) -> Digest {
        Digest::from_slice(&[byte; Digest::LEN]).unwrap()
    }

    /// An entry from a server that states no partition.
    fn entry(selector: u8, created: i64) -> ListedEntry {
        ListedEntry { selector: digest(selector), created, inline: None, partition: None }
    }

    /// An entry that carries `form` as its selector.
    fn carrying(selector: u8, created: i64, form: &[u8]) -> ListedEntry {
        ListedEntry { inline: Some(form.to_vec()), ..entry(selector, created) }
    }

    /// An entry that the server keeps in `partition`.
    fn held(selector: u8, partition: Partition) -> ListedEntry {
        ListedEntry { partition: Some(partition), ..entry(selector, NOW) }
    }

    /// The selector that reads `path`, compressed, with its digest.
    fn compressed(path: &str) -> (Digest, Vec<u8>) {
        let path = vt_path::RelativePathBuf::new(path).unwrap();
        let selector = Selector { paths: [(path, PathSelector::Read)].into() };
        (model::selector_digest(&selector).unwrap(), remote::compress_record(&selector).unwrap())
    }

    fn scope(lineage: &str, base: Option<&str>) -> RunScope {
        RunScope {
            lineage: Some(lineage.into()),
            base: base.map(Str::from),
            default_branch: Some("main".into()),
            ..RunScope::developer()
        }
    }

    const NOW: i64 = 1_000_000;

    /// Whether a run stores the selector and an index entry for it, after a
    /// lookup that read `lists` and found every selector's record.
    fn stores(scope: &RunScope, lists: &[LineageList], selector: u8) -> bool {
        let view = RemoteView::new(scope, lists, &[]);
        RemoteView::stores(Some(&view), &digest(selector), NOW)
    }

    /// A wait ends at its limit, and without one it lasts as long as the
    /// future takes.
    #[tokio::test]
    async fn a_wait_ends_at_its_limit() {
        let limit = Some(Duration::from_millis(1));
        assert_eq!(within(limit, std::future::pending::<u8>()).await, None);
        assert_eq!(within(limit, std::future::ready(1)).await, Some(1));
        assert_eq!(within(None, std::future::ready(1)).await, Some(1));
    }

    /// A real run's task doesn't wait for its miss reason, a dry run's waits
    /// up to the limit, and with the internal env either waits for as long
    /// as the fetches take.
    #[test]
    fn a_real_runs_task_does_not_wait_for_its_miss_reason() {
        assert_eq!(ReasonWait::of(RunKind::Real, false), ReasonWait::None);
        assert_eq!(ReasonWait::of(RunKind::Dry, false), ReasonWait::UpTo(MANIFEST_WAIT));
        assert_eq!(ReasonWait::of(RunKind::Real, true), ReasonWait::Unlimited);
        assert_eq!(ReasonWait::of(RunKind::Dry, true), ReasonWait::Unlimited);
    }

    /// Without a wait, a task gets the reason that is ready when its lookup
    /// ends. One that isn't ready goes on from where the lookup left it:
    /// nothing is asked twice.
    #[tokio::test]
    async fn a_reason_that_is_not_ready_goes_on_after_one_poll() {
        assert_eq!(waited(ReasonWait::None, std::future::ready(1)).await.ok(), Some(1));

        let (sender, receiver) = oneshot::channel();
        let starts = Arc::new(AtomicUsize::new(0));
        let explanation = {
            let starts = Arc::clone(&starts);
            async move {
                starts.fetch_add(1, Ordering::Relaxed);
                receiver.await.unwrap_or(0)
            }
        };
        let Err(rest) = waited(ReasonWait::None, explanation).await else {
            panic!("the reason isn't ready");
        };
        // The one poll started the explanation.
        assert_eq!(starts.load(Ordering::Relaxed), 1);
        sender.send(7).unwrap();
        assert_eq!(rest.await, 7);
        assert_eq!(starts.load(Ordering::Relaxed), 1);
    }

    /// A limited wait hands back the rest at its limit, and an unlimited one
    /// lasts until the answer comes.
    #[tokio::test]
    async fn a_limited_wait_for_a_reason_ends_at_its_limit() {
        let limit = ReasonWait::UpTo(Duration::from_millis(1));
        assert!(waited(limit, std::future::pending::<u8>()).await.is_err());
        assert_eq!(waited(limit, std::future::ready(1)).await.ok(), Some(1));

        // The answer comes from another task, so the first poll finds none.
        let (sender, receiver) = oneshot::channel();
        let slow = async move { receiver.await.unwrap_or(0) };
        let answer = tokio::spawn(async move {
            tokio::task::yield_now().await;
            let _ = sender.send(1);
        });
        assert_eq!(waited(ReasonWait::Unlimited, slow).await.ok(), Some(1));
        answer.await.unwrap();
    }

    fn changed() -> CacheMiss {
        CacheMiss::Changed(Comparison::of_input_files())
    }

    /// A reason that arrives after its task started is in its slot once the
    /// run has waited for the late reasons. An explanation that finds none
    /// leaves the slot empty.
    #[tokio::test]
    async fn a_late_reason_arrives_in_its_slot() {
        let reasons = LateReasons::default();
        let (sender, receiver) = oneshot::channel::<CacheMiss>();
        let late = reasons.spawn(async move { receiver.await.ok() });
        let none = reasons.spawn(async { None });
        assert!(late.get().is_none());

        sender.send(changed()).unwrap();
        reasons.finish(None, &CancellationToken::new()).await;
        assert!(matches!(late.get(), Some(CacheMiss::Changed(_))));
        assert!(none.get().is_none());
        // The run starts again without them.
        assert!(reasons.take().is_empty());
    }

    /// The run waits for its late reasons up to the limit, once for all of
    /// them. One that hasn't arrived by then is dropped, and so is the work
    /// that looks it up.
    #[tokio::test]
    async fn a_late_reason_past_the_limit_is_dropped() {
        let reasons = LateReasons::default();
        let arrived = reasons.spawn(async { Some(changed()) });
        // Dropped with the explanation, which closes `stopped`.
        let (running, stopped) = oneshot::channel::<()>();
        let pending = reasons.spawn(async move {
            let _running = running;
            std::future::pending::<Option<CacheMiss>>().await
        });

        let start = Instant::now();
        reasons.finish(Some(Duration::from_millis(1)), &CancellationToken::new()).await;
        assert!(start.elapsed() < Duration::from_secs(10));
        assert!(arrived.get().is_some());
        assert!(pending.get().is_none());
        assert!(stopped.await.is_err());
    }

    /// Ctrl-C ends the wait for the late reasons, whatever its limit, and
    /// stops the work that looks them up.
    #[tokio::test]
    async fn an_interrupt_drops_the_late_reasons() {
        let reasons = LateReasons::default();
        let (running, stopped) = oneshot::channel::<()>();
        let pending = reasons.spawn(async move {
            let _running = running;
            std::future::pending::<Option<CacheMiss>>().await
        });
        let interrupt = CancellationToken::new();
        interrupt.cancel();
        reasons.finish(None, &interrupt).await;
        assert!(pending.get().is_none());
        assert!(stopped.await.is_err());
    }

    /// A run without a summary stops looking up its miss reasons.
    #[tokio::test]
    async fn dropped_late_reasons_stop() {
        let reasons = LateReasons::default();
        let (running, stopped) = oneshot::channel::<()>();
        let pending = reasons.spawn(async move {
            let _running = running;
            std::future::pending::<Option<CacheMiss>>().await
        });
        drop(reasons.take());
        assert!(stopped.await.is_err());
        assert!(pending.get().is_none());
    }

    /// An entry's time comes from the remote cache. One that no run would
    /// store counts as old.
    #[test]
    fn an_entry_with_an_impossible_time_is_refreshed() {
        let scope = scope("feat", None);
        let lists = [("feat".into(), vec![entry(1, i64::MIN)])];
        assert!(stores(&scope, &lists, 1));
    }

    /// A path set that's new to the branch and to the default branch costs a
    /// selector and an index entry. One that either lists costs neither.
    #[test]
    fn a_new_selector_is_stored_with_an_index_entry() {
        let scope = scope("feat", None);
        let lists = [("feat".into(), vec![entry(1, NOW)]), ("main".into(), vec![entry(2, NOW)])];
        assert!(stores(&scope, &lists, 3));
        assert!(!stores(&scope, &lists, 1));
        assert!(!stores(&scope, &lists, 2));
    }

    /// A stacked pull request copies the entry its base alone lists into its
    /// own lineage, so the pull request stacked on it finds the selector.
    /// The selector goes with every index entry, so it never expires before
    /// an entry that names it.
    #[test]
    fn an_entry_the_base_alone_lists_is_copied() {
        let scope = scope("feat-b", Some("feat-a"));
        let lists = [
            ("feat-b".into(), Vec::new()),
            ("feat-a".into(), vec![entry(1, NOW)]),
            ("main".into(), vec![entry(2, NOW)]),
        ];
        assert!(stores(&scope, &lists, 1));
        assert!(!stores(&scope, &lists, 2));
    }

    /// The push that follows a merge queue reads the entry that the queue
    /// stored under the branch's key, in the partition of its commit. The
    /// entry leads the push to the queue's result and lists nothing for it,
    /// so the push stores the entry in `protected`, where every run reads
    /// it.
    #[test]
    fn an_entry_the_merge_queue_alone_stored_is_copied() {
        let push = GithubRun {
            event: "push".into(),
            git_ref: "refs/heads/main".into(),
            default_branch: Some("main".into()),
            commit: Some("c1".into()),
            ..GithubRun::default()
        };
        let scope = RunScope::resolve(Some(&push), None, &CacheSharingConfig::default());
        let queue = Partition::Queue("c1".into());
        let lists = [("main".into(), vec![held(1, queue), held(2, Partition::Protected)])];
        assert!(stores(&scope, &lists, 1));
        assert!(!stores(&scope, &lists, 2));
        // Both stay candidates for the lookup.
        assert_eq!(listed_selectors(&lists, &[]), [digest(1), digest(2)]);

        // The queue's own run finds its entry stored.
        let queued = GithubRun {
            event: "merge_group".into(),
            git_ref: "refs/heads/gh-readonly-queue/main/pr-1-c1".into(),
            ..push
        };
        let scope = RunScope::resolve(Some(&queued), None, &CacheSharingConfig::default());
        assert!(!stores(&scope, &lists, 1));
        assert!(!stores(&scope, &lists, 2));
        // Another commit's queue stored none of them.
        let lists = [("main".into(), vec![held(1, Partition::Queue("c0".into()))])];
        assert!(stores(&scope, &lists, 1));
    }

    /// An index key holds what any run stored under it, each in its own
    /// partition. An entry that another branch's pull request stored under
    /// this lineage's key, or the default branch's, lists nothing for the
    /// run: it stores its own.
    #[test]
    fn an_entry_of_another_branch_does_not_stop_a_copy() {
        let pull_request = GithubRun {
            event: "pull_request".into(),
            git_ref: "refs/pull/7/merge".into(),
            head_ref: Some("feat".into()),
            base_ref: Some("main".into()),
            default_branch: Some("main".into()),
            ..GithubRun::default()
        };
        // The run reads every `shared` partition.
        let config =
            CacheSharingConfig { trust_all_branches: true, ..CacheSharingConfig::default() };
        let scope = RunScope::resolve(Some(&pull_request), None, &config);
        let (own, other) = (Partition::Shared("feat".into()), Partition::Shared("other".into()));
        let lists = [
            ("feat".into(), vec![held(1, other.clone()), held(2, own.clone())]),
            ("main".into(), vec![held(3, other), held(4, Partition::Protected), held(5, own)]),
        ];
        assert!(stores(&scope, &lists, 1));
        assert!(!stores(&scope, &lists, 2));
        assert!(stores(&scope, &lists, 3));
        assert!(!stores(&scope, &lists, 4));
        assert!(!stores(&scope, &lists, 5));
    }

    /// A selector that a list names past the candidates a lookup tries is
    /// stored again in the run's own lineage, where it becomes the newest
    /// entry: otherwise every run of the lineage would miss it.
    #[test]
    fn a_selector_past_the_candidates_is_stored_again() {
        let scope = scope("feat", None);
        let own = |extra: Option<u8>| {
            let mut entries: Vec<ListedEntry> =
                (10..14).map(|byte| entry(byte, NOW - i64::from(byte))).collect();
            entries.extend(extra.map(|byte| entry(byte, NOW - 100)));
            entries
        };
        let main = |extra: Option<u8>| {
            let mut entries: Vec<ListedEntry> =
                (20..24).map(|byte| entry(byte, NOW - i64::from(byte))).collect();
            entries.extend(extra.map(|byte| entry(byte, NOW - 100)));
            entries
        };
        // The lookup tries four entries of each lineage: eight candidates.
        let lists = [("feat".into(), own(Some(1))), ("main".into(), main(None))];
        assert!(!stores(&scope, &lists, 13));
        assert!(!stores(&scope, &lists, 23));
        // The fifth entry of the own lineage is past them.
        assert!(stores(&scope, &lists, 1));
        // So is the fifth entry of the default branch.
        let lists = [("feat".into(), own(None)), ("main".into(), main(Some(2)))];
        assert!(stores(&scope, &lists, 2));
    }

    /// An entry half the retention old is stored again with its selector, so
    /// neither expires before the results it leads to.
    #[test]
    fn an_old_entry_of_the_own_lineage_is_refreshed() {
        let scope = scope("main", None);
        let half = i64::try_from(RETENTION.as_secs() / 2).unwrap();
        let fresh = [("main".into(), vec![entry(1, NOW - half)])];
        assert!(!stores(&scope, &fresh, 1));
        let old = [("main".into(), vec![entry(1, NOW - half - 1)])];
        assert!(stores(&scope, &old, 1));
        // The newest entry of a selector counts.
        let both = [("main".into(), vec![entry(1, NOW), entry(1, NOW - half - 1)])];
        assert!(!stores(&scope, &both, 1));
    }

    /// The runs that know no branch write one lineage's index, and read it.
    #[test]
    fn a_run_without_a_branch_writes_the_index_such_runs_share() {
        let scope = RunScope { lineage: None, ..scope("main", None) };
        let own = scope.index_lineage();
        assert_eq!(scope.read_lineages(), [own.clone(), Str::from("main")]);
        let lists = [(own, vec![entry(1, NOW)]), ("main".into(), Vec::new())];
        assert!(!stores(&scope, &lists, 1));
        assert!(stores(&scope, &lists, 2));
    }

    #[test]
    fn a_run_that_read_no_index_stores_both() {
        assert!(RemoteView::stores(None, &digest(1), NOW));
    }

    /// A list names the selector among the candidates, and the remote cache
    /// no longer has its record: it expired before the entry, or its store
    /// failed. The run stores it again with a new index entry.
    #[test]
    fn a_selector_without_its_record_is_stored_again() {
        let scope = scope("feat", None);
        let lists = [("feat".into(), vec![entry(1, NOW)]), ("main".into(), vec![entry(2, NOW)])];
        let stores = |missing: &[Digest], selector: u8| {
            let view = RemoteView::new(&scope, &lists, missing);
            RemoteView::stores(Some(&view), &digest(selector), NOW)
        };
        assert!(!stores(&[], 1));
        assert!(stores(&[digest(1)], 1));
        assert!(stores(&[digest(2)], 2));
        // The other selector's record is still there.
        assert!(!stores(&[digest(2)], 1));
    }

    /// Each list gives the first form it carries of a selector, and equal
    /// forms count once.
    #[test]
    fn carried_selectors_are_one_per_list_and_distinct() {
        let lists = vec![
            (
                Str::from("feat"),
                vec![entry(1, 30), carrying(1, 20, b"first"), carrying(1, 10, b"second")],
            ),
            (Str::from("base"), vec![carrying(1, 5, b"first"), carrying(2, 5, b"other")]),
            (Str::from("main"), vec![carrying(1, 1, b"third")]),
        ];
        assert_eq!(carried_selectors(&lists, &digest(1)), [b"first".to_vec(), b"third".to_vec()]);
        assert!(carried_selectors(&lists, &digest(3)).is_empty());
    }

    /// Any writer of a class the run reads can store another selector under
    /// a key or in an entry. A lookup passes over it and takes the form that
    /// holds the selector the digest names.
    #[test]
    fn a_form_that_holds_another_selector_is_passed_over() {
        let (digest, form) = compressed("src/a.txt");
        let (_, other) = compressed("src/b.txt");
        let forms = vec![b"not a selector".to_vec(), other.clone(), form.clone()];
        let (taken, selector) = named_selector(&digest, forms, true).unwrap();
        assert_eq!(taken, form);
        assert_eq!(model::selector_digest(&selector).unwrap(), digest);

        assert!(named_selector(&digest, vec![other.clone()], true).is_none());
        // The local store keeps a selector it checked, so its form is taken
        // as it is.
        assert!(named_selector(&digest, vec![other], false).is_some());
    }

    /// The index entry carries a small selector, in one store. A larger one
    /// is stored under its own key first.
    #[test]
    fn a_small_selector_is_stored_in_its_index_entry() {
        let scope = scope("feat", Some("main"));
        let used = Used {
            weak: digest(9),
            selector: digest(1),
            trust: TrustClass::Shared("feat".into()),
            strong: digest(8),
            envs: digest(7),
        };
        let index_key = model::index_key(&scope.index_lineage(), &used.weak);

        let small: Arc<[u8]> = vec![1; remote::INLINE_SELECTOR_MAX].into();
        let stores = ExecutionCache::index_stores(&scope, &used, &small, None, false).unwrap();
        let [(key, value)] = stores.as_slice() else {
            panic!("expected one store, got {}", stores.len());
        };
        assert_eq!(*key, index_key);
        let entry: IndexEntry = deserialize_cache(value).unwrap();
        assert_eq!(entry.inline.as_deref(), Some(&*small));

        let large: Arc<[u8]> = vec![1; remote::INLINE_SELECTOR_MAX + 1].into();
        let stores = ExecutionCache::index_stores(&scope, &used, &large, None, false).unwrap();
        let [(selector_key, selector), (key, value)] = stores.as_slice() else {
            panic!("expected two stores, got {}", stores.len());
        };
        assert_eq!(*selector_key, model::selector_key(&used.selector));
        assert_eq!(selector, &large);
        assert_eq!(*key, index_key);
        let entry: IndexEntry = deserialize_cache(value).unwrap();
        assert_eq!(
            entry,
            IndexEntry { selector: used.selector, created: entry.created, inline: None }
        );
    }

    fn computed(byte: u8) -> Computed {
        Computed { digest: digest(byte), selector: Arc::from(Vec::new()), strong: digest(byte) }
    }

    /// The lineages take turns, each giving its newest entry that isn't a
    /// candidate yet, without those the local phase already tried.
    #[test]
    fn listed_selectors_take_turns_and_are_distinct() {
        let lists = [
            ("feat".into(), vec![entry(2, 10), entry(1, 30)]),
            ("main".into(), vec![entry(3, 40), entry(1, 20), entry(4, 5)]),
        ];
        assert_eq!(listed_selectors(&lists, &[computed(4)]), [digest(1), digest(3), digest(2)]);

        // A lineage keeps its turns however many newer entries another lists.
        let main: Vec<ListedEntry> = (1..=8).map(|byte| entry(byte, i64::from(byte))).collect();
        let lists = [("feat".into(), vec![entry(0, 0)]), ("main".into(), main)];
        let listed = listed_selectors(&lists, &[]);
        assert_eq!(listed.len(), MAX_CANDIDATES);
        assert_eq!(listed[..3], [digest(0), digest(8), digest(7)]);

        let many: Vec<ListedEntry> = (0..20).map(|byte| entry(byte, i64::from(byte))).collect();
        let lists = [("main".into(), many)];
        assert_eq!(listed_selectors(&lists, &[]).len(), MAX_CANDIDATES);
    }
}
