//! What a run reads and writes in the cache: the two labels that keep runs
//! apart.
//!
//! - **Lineage** is the branch a run belongs to. It decides which selector
//!   lists the run reads and writes, and the run hashes it into their keys.
//! - **Trust class** decides whose results the run accepts. A remote cache's
//!   server keeps each entry in the partition that the credentials of its
//!   store earn: `protected`, `shared:<branch>` or `queue:<commit>`. A fetch
//!   names the partitions it accepts.

use std::{ffi::OsStr, io::Read as _, sync::Arc};

use rustc_hash::FxHashMap;
use vt_casefold::EnvName;
use vt_graph::config::CacheSharingConfig;
use vt_path::AbsolutePath;
use vt_remote_cache::{Accept, Partition};
use vt_str::Str;

use super::{
    git::GitRepository,
    model::{Accepted, Origin, TrustClass},
};

/// The default branch of a checkout that names none: a workspace outside a
/// repository, or a repository without `origin/HEAD`, `main` or `master`.
const FALLBACK_DEFAULT_BRANCH: &str = "main";

/// The largest GitHub event payload read for the default branch's name.
const MAX_EVENT_SIZE: u64 = 4 << 20;

/// The lineage of the runs that know no branch: a tag, a detached commit,
/// a workspace outside a repository. They share one index, so such a run
/// finds what another stored. No branch has this name: a ref name holds no
/// space.
const NO_BRANCH_LINEAGE: &str = "(no branch)";

/// The branch prefix of the commits a GitHub merge queue builds:
/// `gh-readonly-queue/<target branch>/pr-<number>-<commit>`.
const MERGE_QUEUE_PREFIX: &str = "gh-readonly-queue/";

/// What a GitHub Actions job says about its run.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GithubRun {
    /// `GITHUB_EVENT_NAME`: what started the run.
    pub event: Str,
    /// `GITHUB_REF`: the ref the run builds.
    pub git_ref: Str,
    /// `GITHUB_HEAD_REF`: a pull request's head branch.
    pub head_ref: Option<Str>,
    /// `GITHUB_BASE_REF`: a pull request's base branch.
    pub base_ref: Option<Str>,
    /// The repository's default branch, from the event payload.
    pub default_branch: Option<Str>,
    /// `GITHUB_SHA`.
    pub commit: Option<Str>,
    /// `GITHUB_RUN_ID`.
    pub run_id: Option<Str>,
}

impl GithubRun {
    /// The run of the GitHub Actions job whose environment `env` reads.
    /// `None` outside GitHub Actions.
    pub fn from_env(env: impl Fn(&str) -> Option<Str>) -> Option<Self> {
        if env("GITHUB_ACTIONS").as_deref() != Some("true") {
            return None;
        }
        let named = |name: &str| env(name).filter(|value| !value.is_empty());
        Some(Self {
            event: named("GITHUB_EVENT_NAME").unwrap_or_default(),
            git_ref: named("GITHUB_REF").unwrap_or_default(),
            head_ref: named("GITHUB_HEAD_REF"),
            base_ref: named("GITHUB_BASE_REF"),
            default_branch: named("GITHUB_EVENT_PATH")
                .and_then(|path| event_default_branch(AbsolutePath::new(path.as_str())?)),
            commit: named("GITHUB_SHA"),
            run_id: named("GITHUB_RUN_ID"),
        })
    }

    /// The branch `git_ref` names, if it names one.
    fn branch(&self) -> Option<&str> {
        self.git_ref.strip_prefix("refs/heads/").filter(|branch| !branch.is_empty())
    }
}

/// `repository.default_branch` of the event payload at `path`.
fn event_default_branch(path: &AbsolutePath) -> Option<Str> {
    let file = std::fs::File::open(path.as_path()).ok()?;
    let mut payload = Vec::new();
    file.take(MAX_EVENT_SIZE).read_to_end(&mut payload).ok()?;
    let payload: serde_json::Value = serde_json::from_slice(&payload).ok()?;
    let branch = payload.get("repository")?.get("default_branch")?.as_str()?;
    (!branch.is_empty()).then(|| Str::from(branch))
}

/// The branch a merge queue's branch `branch` targets.
fn merge_queue_target(branch: &str) -> Option<&str> {
    let (target, _group) = branch.strip_prefix(MERGE_QUEUE_PREFIX)?.rsplit_once('/')?;
    (!target.is_empty()).then_some(target)
}

/// The `shared` partitions that a run names in a fetch: the one of a pull
/// request first, whatever its head branch is called, since the server names
/// it after the head, then those of `branches`.
fn shared_partitions(own: Option<&TrustClass>, branches: impl Iterator<Item = Str>) -> Vec<Accept> {
    let head = match own {
        Some(TrustClass::Shared(head)) => Some(head.clone()),
        _ => None,
    };
    let mut accepts = Vec::new();
    for branch in head.into_iter().chain(branches) {
        let accept = Accept::Partition(Partition::Shared(branch));
        if !accepts.contains(&accept) {
            accepts.push(accept);
        }
    }
    accepts
}

/// Which servers take the stores of a run that authenticates them with a
/// GitHub Actions token, going by the reference server's write policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stores {
    /// None: the policy rejects the run's token.
    No,
    /// Servers of protocol version 2 and later. They keep the entries of a
    /// pull request and of a merge queue run apart from a protected
    /// branch's. A version 1 server would hand a pull request's to every
    /// reader, and rejects a merge queue's token.
    Version2,
    /// Every server.
    Any,
}

/// The lineages and trust class of one run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunScope {
    /// The run's branch, whose index it writes. `None` on a tag or a
    /// detached commit: such a run writes the index of
    /// [`NO_BRANCH_LINEAGE`].
    pub lineage: Option<Str>,
    /// The branch a pull request targets.
    pub base: Option<Str>,
    /// The repository's default branch.
    pub default_branch: Option<Str>,
    /// The class of the results the run builds: what they count as in the
    /// local store, and for a run that [`Stores`], the partition the
    /// reference server gives them.
    pub produces: TrustClass,
    /// What the run accepts from a remote cache, in the order a lookup
    /// tries it. The run accepts the same from the local store, after the
    /// `local` results if it produces them.
    pub accepts: Vec<Accept>,
    /// Which servers' write policy accepts this run's stores.
    pub stores: Stores,
    /// The commit the run builds, if the run knows it.
    pub commit: Option<Str>,
    /// The CI run, if this is a CI job.
    pub ci_run: Option<Str>,
}

impl RunScope {
    /// A run on a developer machine that knows no branch and accepts the
    /// results of every branch.
    #[cfg(test)]
    #[must_use]
    pub fn developer() -> Self {
        Self {
            lineage: None,
            base: None,
            default_branch: None,
            produces: TrustClass::Local,
            accepts: vec![Accept::Partition(Partition::Protected), Accept::AnyShared],
            stores: Stores::No,
            commit: None,
            ci_run: None,
        }
    }

    /// The scope of the run in the session whose environment is `envs`, in
    /// `repository` if its workspace is in one, with the names and trust
    /// settings of `config`.
    #[must_use]
    pub fn detect(
        envs: &FxHashMap<EnvName<Arc<OsStr>>, Arc<OsStr>>,
        repository: Option<&GitRepository>,
        config: &CacheSharingConfig,
    ) -> Self {
        let github = GithubRun::from_env(|name| {
            envs.get(EnvName::from_ref(OsStr::new(name)))
                .and_then(|value| value.to_str())
                .map(Str::from)
        });
        Self::resolve(github.as_ref(), repository, config)
    }

    /// The scope of a run: of the GitHub Actions job `github`, or else of a
    /// run on a developer machine or in a CI system this doesn't detect.
    ///
    /// | Run                                              | Produces          | Accepts                                                  | Stores    |
    /// | ------------------------------------------------ | ----------------- | -------------------------------------------------------- | --------- |
    /// | Push to a protected branch                       | `protected`       | `protected`, `queue:<commit>`                            | Yes       |
    /// | The merge queue of a protected branch            | `queue:<commit>`  | `protected`, `queue:<commit>`                            | Version 2 |
    /// | Any other run on a protected branch, or on a tag | `shared:<branch>` | `protected`                                              | No        |
    /// | Pull request                                     | `shared:<head>`   | `protected`, `shared:<head>`, `shared:<base>`            | Version 2 |
    /// | A run on any other branch                        | `shared:<branch>` | `protected`, `shared:<branch>`                           | No        |
    /// | Outside GitHub Actions, on a protected branch    | `local`           | `local`, `protected`                                     | Not known |
    /// | Outside GitHub Actions, anywhere else            | `local`           | `local`, `protected`, `shared:<branch>`, `shared:<base>` | Not known |
    ///
    /// The protected branches are the default branch and those `config`
    /// names. `<commit>` is the commit the run builds, and the run names no
    /// `queue` partition if it doesn't know it. A run accepts `shared:<base>`,
    /// and one that is no pull request `shared:<branch>`, only if the branch
    /// isn't protected: what a protected branch built is in `protected`.
    ///
    /// With `accept_shared_results`, the rows that accept no `shared` result
    /// accept those of every branch, as `shared:*`. With
    /// `trust_all_branches`, the other rows do, in place of the branches they
    /// name.
    ///
    /// "Stores" is which servers' write policy accepts the job's token, see
    /// [`Stores`]. Outside GitHub Actions the run has no such token, and the
    /// remote cache's `access` decides.
    ///
    /// What a run accepts follows its ref, whatever started it. What it
    /// produces follows the event: `pull_request_target` runs on the default
    /// branch's ref and can build a pull request's code.
    ///
    /// "Produces" is the class of the results the run builds in the local
    /// store. In a remote cache the server assigns the partition, and gives
    /// the runs that store the one this table names.
    #[must_use]
    pub fn resolve(
        github: Option<&GithubRun>,
        repository: Option<&GitRepository>,
        config: &CacheSharingConfig,
    ) -> Self {
        let default_branch = config
            .default_branch
            .clone()
            .or_else(|| github.and_then(|github| github.default_branch.clone()))
            .or_else(|| repository.and_then(GitRepository::default_branch))
            .unwrap_or_else(|| Str::from(FALLBACK_DEFAULT_BRANCH));
        let is_protected = |branch: &str| {
            branch == default_branch.as_str()
                || config.protected_branches.iter().any(|protected| protected == branch)
        };

        let mut scope = Self {
            lineage: None,
            base: None,
            produces: TrustClass::Local,
            accepts: Vec::new(),
            stores: Stores::No,
            commit: None,
            ci_run: None,
            default_branch: None,
        };
        // Whether the run is on a protected branch, its merge queue, or a
        // tag.
        let mut protected_ref = false;
        // The partition a server gives the run's stores.
        let mut own: Option<TrustClass> = None;
        // The commit whose merge queue results the run accepts.
        let mut queue: Option<Str> = None;
        if let Some(github) = github {
            scope.commit.clone_from(&github.commit);
            scope.ci_run.clone_from(&github.run_id);
            let branch = github.branch();
            let queue_target = branch.and_then(merge_queue_target);
            match (github.event.as_str(), branch) {
                ("pull_request", _) => {
                    scope.lineage.clone_from(&github.head_ref);
                    scope.base.clone_from(&github.base_ref);
                    if let Some(head) = &github.head_ref {
                        own = Some(TrustClass::Shared(head.clone()));
                        scope.stores = Stores::Version2;
                    }
                }
                ("merge_group", _) if queue_target.is_some() => {
                    // The run builds the commit that the target branch is
                    // to move to. A server takes the stores of a protected
                    // branch's queue alone, and keeps them by that commit,
                    // where the push that moves the branch finds them.
                    let target = queue_target.unwrap_or_default();
                    scope.lineage = Some(Str::from(target));
                    if is_protected(target) {
                        protected_ref = true;
                        if let Some(commit) = &github.commit {
                            own = Some(TrustClass::Queue(commit.clone()));
                            queue = Some(commit.clone());
                            scope.stores = Stores::Version2;
                        }
                    }
                }
                (event, Some(branch)) => {
                    scope.lineage = Some(Str::from(branch));
                    if is_protected(branch) {
                        protected_ref = true;
                        if event == "push" {
                            own = Some(TrustClass::Protected);
                            queue.clone_from(&github.commit);
                            scope.stores = Stores::Any;
                        }
                    }
                }
                (_, None) => protected_ref = github.git_ref.starts_with("refs/tags/"),
            }
        } else {
            scope.lineage = repository.and_then(GitRepository::current_branch);
        }
        if config.branch.is_some() {
            scope.lineage.clone_from(&config.branch);
        }
        if config.base_branch.is_some() {
            scope.base.clone_from(&config.base_branch);
        }
        if github.is_none() {
            // Nothing says what started the run, so its branch alone decides
            // what it accepts: a build of a protected branch takes no pull
            // request's result from the remote cache.
            protected_ref = scope.lineage.as_deref().is_some_and(is_protected);
        }

        let mut accepts = vec![Accept::Partition(Partition::Protected)];
        accepts.extend(queue.map(|commit| Accept::Partition(Partition::Queue(commit))));
        let any_shared =
            if protected_ref { config.accept_shared_results } else { config.trust_all_branches };
        if any_shared {
            accepts.push(Accept::AnyShared);
        } else if !protected_ref {
            let named = [&scope.lineage, &scope.base]
                .into_iter()
                .flatten()
                .filter(|branch| !is_protected(branch))
                .cloned();
            accepts.extend(shared_partitions(own.as_ref(), named));
        }
        scope.accepts = accepts;
        scope.produces = match (own, github) {
            (Some(own), _) => own,
            // A run in CI that stores nothing remotely: its results stay in
            // the local store, under its branch.
            (None, Some(_)) => TrustClass::Shared(scope.index_lineage()),
            (None, None) => TrustClass::Local,
        };
        scope.default_branch = Some(default_branch);
        scope
    }

    /// What the run accepts from the local store, in the order a lookup
    /// tries it: what this machine built outside GitHub Actions, then what
    /// the run accepts from a remote cache.
    #[must_use]
    pub fn accepted(&self) -> Vec<Accepted> {
        let local =
            matches!(self.produces, TrustClass::Local).then(|| Accepted::Class(TrustClass::Local));
        local.into_iter().chain(self.accepts.iter().map(Accepted::of_remote)).collect()
    }

    /// What a fetch from a remote cache names: the partitions whose entries
    /// the run accepts, `protected` first.
    #[must_use]
    pub fn accepted_remote(&self) -> &[Accept] {
        &self.accepts
    }

    /// The partition that the reference server gives the run's stores.
    /// `None` for a run whose stores its write policy rejects, and outside
    /// GitHub Actions, where the server's own policy decides.
    #[must_use]
    pub fn own_partition(&self) -> Option<Partition> {
        if self.stores == Stores::No { None } else { self.produces.remote() }
    }

    /// Whether an index entry in `partition` counts as stored for the run's
    /// lineage: one in `protected`, where every run reads it, or in the
    /// run's own partition. An entry of another partition is a candidate
    /// for the lookup and nothing more, so the run stores its own.
    ///
    /// Every entry counts for a run that doesn't know its partition, and
    /// from a server that states none.
    #[must_use]
    pub fn lists(&self, partition: Option<&Partition>) -> bool {
        match (self.own_partition(), partition) {
            (None, _) | (_, None) => true,
            (Some(own), Some(partition)) => *partition == Partition::Protected || *partition == own,
        }
    }

    /// Whether the run stores a result it restored from `partition` again,
    /// in its own partition: it does for a partition it names in its fetch,
    /// other than `protected` and its own. A pull request endorses what its
    /// base built, and a push to a protected branch what the merge queue
    /// built for its commit. A result the run accepted as one of every
    /// `shared` partition stays where it is.
    ///
    /// A run that stores nothing, or outside GitHub Actions, endorses
    /// nothing.
    #[must_use]
    pub fn endorses(&self, partition: Option<&Partition>) -> bool {
        let (Some(own), Some(partition)) = (self.own_partition(), partition) else {
            return false;
        };
        *partition != Partition::Protected
            && *partition != own
            && self.accepts.iter().any(|accept| match accept {
                Accept::Partition(named) => named == partition,
                Accept::AnyShared => false,
            })
    }

    /// The lineage whose index and manifests the run writes: its branch, or
    /// the one that the runs without a branch share.
    #[must_use]
    pub fn index_lineage(&self) -> Str {
        self.lineage.clone().unwrap_or_else(|| Str::from(NO_BRANCH_LINEAGE))
    }

    /// The lineages whose index the run reads: its own, its base, and the
    /// default branch, in that order, each once.
    #[must_use]
    pub fn read_lineages(&self) -> Vec<Str> {
        let mut lineages: Vec<Str> = Vec::with_capacity(3);
        let named = [&self.base, &self.default_branch].into_iter().flatten().cloned();
        for lineage in std::iter::once(self.index_lineage()).chain(named) {
            if !lineages.contains(&lineage) {
                lineages.push(lineage);
            }
        }
        lineages
    }

    /// The origin of the results this run produces.
    #[must_use]
    pub fn origin(&self) -> Origin {
        Origin {
            branch: self.lineage.clone(),
            commit: self.commit.clone(),
            ci_run: self.ci_run.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_lineages_are_ordered_and_distinct() {
        let scope = RunScope {
            lineage: Some("feat".into()),
            base: Some("main".into()),
            default_branch: Some("main".into()),
            ..RunScope::developer()
        };
        assert_eq!(scope.read_lineages(), [Str::from("feat"), Str::from("main")]);
        // A run that knows no branch at all reads the index such runs share.
        assert_eq!(RunScope::developer().read_lineages(), [Str::from(NO_BRANCH_LINEAGE)]);
    }

    fn github(event: &str, git_ref: &str) -> GithubRun {
        GithubRun {
            event: event.into(),
            git_ref: git_ref.into(),
            default_branch: Some("main".into()),
            commit: Some("5aeb9d01".into()),
            run_id: Some("42".into()),
            ..GithubRun::default()
        }
    }

    fn resolve(github: &GithubRun, config: &CacheSharingConfig) -> RunScope {
        RunScope::resolve(Some(github), None, config)
    }

    /// The commit that [`github`] runs build.
    const COMMIT: &str = "5aeb9d01";

    /// (lineage, base, produces, stores)
    type Row<'a> = (Option<&'a str>, Option<&'a str>, &'a str, Stores);

    fn row<'a>(scope: &'a RunScope, produces: &'a mut Str) -> Row<'a> {
        *produces = scope.produces.name();
        (scope.lineage.as_deref(), scope.base.as_deref(), produces.as_str(), scope.stores)
    }

    /// Assert the row of `scope`, and what it accepts from a remote cache and
    /// from the local store, by name.
    #[track_caller]
    fn assert_scope(scope: &RunScope, expected: Row<'_>, remote: &[&str], local: &[&str]) {
        let mut produces = Str::default();
        assert_eq!(row(scope, &mut produces), expected);
        let names: Vec<Str> = scope.accepted_remote().iter().map(Accept::name).collect();
        assert_eq!(names, remote, "accepted from a remote cache");
        let names: Vec<Str> = scope
            .accepted()
            .iter()
            .map(|accepted| match accepted {
                Accepted::Class(trust) => trust.name(),
                Accepted::AnyShared => Accept::AnyShared.name(),
            })
            .collect();
        assert_eq!(names, local, "accepted from the local store");
    }

    /// As [`assert_scope`], for a run in GitHub Actions: it accepts the same
    /// from both.
    #[track_caller]
    fn assert_ci(scope: &RunScope, expected: Row<'_>, accepts: &[&str]) {
        assert_scope(scope, expected, accepts, accepts);
    }

    fn pull_request(head: &str, base: &str) -> GithubRun {
        GithubRun {
            head_ref: Some(head.into()),
            base_ref: Some(base.into()),
            ..github("pull_request", "refs/pull/7/merge")
        }
    }

    fn shared(branch: &str) -> Partition {
        Partition::Shared(branch.into())
    }

    fn queue(commit: &str) -> Partition {
        Partition::Queue(commit.into())
    }

    /// A push to a protected branch stores `protected` results, and also
    /// accepts what the merge queue built for the commit it moves the branch
    /// to.
    #[test]
    fn a_push_to_the_default_branch_is_protected() {
        let scope = resolve(&github("push", "refs/heads/main"), &CacheSharingConfig::default());
        assert_ci(
            &scope,
            (Some("main"), None, "protected", Stores::Any),
            &["protected", "queue:5aeb9d01"],
        );
        assert_eq!(scope.read_lineages(), [Str::from("main")]);
        assert_eq!(scope.own_partition(), Some(Partition::Protected));
        assert_eq!(scope.origin().commit.as_deref(), Some(COMMIT));
        assert_eq!(scope.origin().ci_run.as_deref(), Some("42"));

        // A push that doesn't know its commit names no queue.
        let run = GithubRun { commit: None, ..github("push", "refs/heads/main") };
        let scope = resolve(&run, &CacheSharingConfig::default());
        assert_ci(&scope, (Some("main"), None, "protected", Stores::Any), &["protected"]);
    }

    /// A merge queue's run builds the commit its target is to move to, and
    /// the server keeps its results by that commit. A version 1 server
    /// rejects its token.
    #[test]
    fn a_merge_queue_run_stores_by_its_commit() {
        let config = CacheSharingConfig::default();
        let queue_of = |target: &str| {
            github(
                "merge_group",
                &vt_str::format!("refs/heads/gh-readonly-queue/{target}/pr-12-5aeb9d01"),
            )
        };
        let scope = resolve(&queue_of("main"), &config);
        assert_ci(
            &scope,
            (Some("main"), None, "queue:5aeb9d01", Stores::Version2),
            &["protected", "queue:5aeb9d01"],
        );
        assert_eq!(scope.own_partition(), Some(queue(COMMIT)));
        // A run that can't name its commit has no partition to read or
        // write.
        let run = GithubRun { commit: None, ..queue_of("main") };
        assert_ci(
            &resolve(&run, &config),
            (Some("main"), None, "shared:main", Stores::No),
            &["protected"],
        );
        // No server takes the stores of another branch's queue.
        assert_ci(
            &resolve(&queue_of("feat/stack"), &config),
            (Some("feat/stack"), None, "shared:feat/stack", Stores::No),
            &["protected", "shared:feat/stack"],
        );
    }

    /// A pull request accepts the `shared` results of its own branch and of
    /// its base, and no other branch's.
    #[test]
    fn a_pull_request_shares_with_its_own_branch_and_its_base() {
        let scope = resolve(&pull_request("feat-b", "feat-a"), &CacheSharingConfig::default());
        // A version 1 server would hand a pull request's entries to every
        // reader.
        assert_ci(
            &scope,
            (Some("feat-b"), Some("feat-a"), "shared:feat-b", Stores::Version2),
            &["protected", "shared:feat-b", "shared:feat-a"],
        );
        assert_eq!(
            scope.read_lineages(),
            [Str::from("feat-b"), Str::from("feat-a"), Str::from("main")]
        );
        assert_eq!(scope.own_partition(), Some(shared("feat-b")));

        // What a protected base built is in `protected`.
        let scope = resolve(&pull_request("feat", "main"), &CacheSharingConfig::default());
        assert_ci(
            &scope,
            (Some("feat"), Some("main"), "shared:feat", Stores::Version2),
            &["protected", "shared:feat"],
        );
        // The server names a pull request's partition after its head, also
        // where the head has a protected branch's name.
        let config = CacheSharingConfig {
            protected_branches: vec!["release".into()],
            ..CacheSharingConfig::default()
        };
        assert_ci(
            &resolve(&pull_request("release", "main"), &config),
            (Some("release"), Some("main"), "shared:release", Stores::Version2),
            &["protected", "shared:release"],
        );
    }

    /// A scheduled or manual run on the default branch, `pull_request_target`
    /// and a run on a tag restore what pushes built, and store nothing.
    #[test]
    fn other_runs_on_protected_refs_read_protected_results() {
        let config = CacheSharingConfig::default();
        for event in ["schedule", "workflow_dispatch", "pull_request_target"] {
            let scope = resolve(&github(event, "refs/heads/main"), &config);
            assert_ci(&scope, (Some("main"), None, "shared:main", Stores::No), &["protected"]);
            assert_eq!(scope.own_partition(), None, "{event}");
        }
        for event in ["push", "release"] {
            let scope = resolve(&github(event, "refs/tags/v1.0.0"), &config);
            assert_ci(&scope, (None, None, "shared:(no branch)", Stores::No), &["protected"]);
            // A run without a branch reads the index such runs share, and
            // the default branch's.
            assert_eq!(scope.read_lineages(), [Str::from(NO_BRANCH_LINEAGE), Str::from("main")]);
        }
    }

    #[test]
    fn a_run_on_another_branch_reads_its_branch_and_stores_nothing() {
        let config = CacheSharingConfig::default();
        for event in ["push", "workflow_dispatch"] {
            let scope = resolve(&github(event, "refs/heads/feat"), &config);
            assert_ci(
                &scope,
                (Some("feat"), None, "shared:feat", Stores::No),
                &["protected", "shared:feat"],
            );
        }
    }

    /// `accept_shared_results` lets the runs on protected branches, their
    /// merge queues and tags accept the `shared` results of every branch.
    /// It changes nothing for other runs.
    #[test]
    fn config_names_protected_branches_and_lets_them_accept_shared_results() {
        let config = CacheSharingConfig {
            protected_branches: vec!["release/1.x".into()],
            accept_shared_results: true,
            ..CacheSharingConfig::default()
        };
        let scope = resolve(&github("push", "refs/heads/release/1.x"), &config);
        assert_ci(
            &scope,
            (Some("release/1.x"), None, "protected", Stores::Any),
            &["protected", "queue:5aeb9d01", "shared:*"],
        );
        assert_eq!(scope.read_lineages(), [Str::from("release/1.x"), Str::from("main")]);
        // What the default branch produces doesn't change.
        let scope = resolve(&github("push", "refs/heads/main"), &config);
        assert_ci(
            &scope,
            (Some("main"), None, "protected", Stores::Any),
            &["protected", "queue:5aeb9d01", "shared:*"],
        );
        let scope = resolve(&github("schedule", "refs/heads/main"), &config);
        assert_ci(
            &scope,
            (Some("main"), None, "shared:main", Stores::No),
            &["protected", "shared:*"],
        );
        let scope = resolve(
            &github("merge_group", "refs/heads/gh-readonly-queue/main/pr-12-5aeb9d01"),
            &config,
        );
        assert_ci(
            &scope,
            (Some("main"), None, "queue:5aeb9d01", Stores::Version2),
            &["protected", "queue:5aeb9d01", "shared:*"],
        );
        let scope = resolve(&github("push", "refs/tags/v1.0.0"), &config);
        assert_ci(
            &scope,
            (None, None, "shared:(no branch)", Stores::No),
            &["protected", "shared:*"],
        );
        assert_ci(
            &resolve(&pull_request("feat", "main"), &config),
            (Some("feat"), Some("main"), "shared:feat", Stores::Version2),
            &["protected", "shared:feat"],
        );
    }

    /// `trust_all_branches` lets the runs that aren't on a protected ref
    /// accept the `shared` results of every branch, in place of their own
    /// branch's and their base's. It changes nothing for a protected ref.
    #[test]
    fn config_lets_other_runs_trust_all_branches() {
        let config =
            CacheSharingConfig { trust_all_branches: true, ..CacheSharingConfig::default() };
        assert_ci(
            &resolve(&pull_request("feat-b", "feat-a"), &config),
            (Some("feat-b"), Some("feat-a"), "shared:feat-b", Stores::Version2),
            &["protected", "shared:*"],
        );
        assert_ci(
            &resolve(&github("push", "refs/heads/feat"), &config),
            (Some("feat"), None, "shared:feat", Stores::No),
            &["protected", "shared:*"],
        );
        assert_ci(
            &resolve(&github("push", "refs/heads/main"), &config),
            (Some("main"), None, "protected", Stores::Any),
            &["protected", "queue:5aeb9d01"],
        );
        assert_ci(
            &resolve(&github("schedule", "refs/heads/main"), &config),
            (Some("main"), None, "shared:main", Stores::No),
            &["protected"],
        );
        // Outside GitHub Actions, on a branch, on none, and on a protected
        // one.
        let on = |branch: Option<&str>| {
            let config = CacheSharingConfig { branch: branch.map(Str::from), ..config.clone() };
            RunScope::resolve(None, None, &config)
        };
        assert_scope(
            &on(Some("feat")),
            (Some("feat"), None, "local", Stores::No),
            &["protected", "shared:*"],
            &["local", "protected", "shared:*"],
        );
        assert_scope(
            &on(None),
            (None, None, "local", Stores::No),
            &["protected", "shared:*"],
            &["local", "protected", "shared:*"],
        );
        assert_scope(
            &on(Some("main")),
            (Some("main"), None, "local", Stores::No),
            &["protected"],
            &["local", "protected"],
        );
    }

    #[test]
    fn config_overrides_the_branch_names() {
        let config = CacheSharingConfig {
            branch: Some("mr-7".into()),
            base_branch: Some("develop".into()),
            default_branch: Some("trunk".into()),
            ..CacheSharingConfig::default()
        };
        // Outside GitHub Actions, where nothing else names them.
        let scope = RunScope::resolve(None, None, &config);
        assert_scope(
            &scope,
            (Some("mr-7"), Some("develop"), "local", Stores::No),
            &["protected", "shared:mr-7", "shared:develop"],
            &["local", "protected", "shared:mr-7", "shared:develop"],
        );
        assert_eq!(scope.default_branch.as_deref(), Some("trunk"));
        // A push to the branch config calls the default is protected.
        let scope = resolve(
            &github("push", "refs/heads/trunk"),
            &CacheSharingConfig { branch: None, base_branch: None, ..config.clone() },
        );
        assert_ci(
            &scope,
            (Some("trunk"), None, "protected", Stores::Any),
            &["protected", "queue:5aeb9d01"],
        );
        // The server names a pull request's partition after its head, so the
        // run accepts that one first, whatever config calls its branch.
        let scope = resolve(&pull_request("feat", "trunk"), &config);
        assert_ci(
            &scope,
            (Some("mr-7"), Some("develop"), "shared:feat", Stores::Version2),
            &["protected", "shared:feat", "shared:mr-7", "shared:develop"],
        );
    }

    /// Outside GitHub Actions nothing says what started a run, so its branch
    /// decides what it accepts from the remote cache: on a protected branch,
    /// no pull request's result, and on another, those of its own branch.
    /// What the machine built itself is `local`, which it accepts on every
    /// branch.
    #[test]
    fn a_run_outside_github_actions_accepts_by_its_branch() {
        let on = |branch: &str, config: &CacheSharingConfig| {
            let config = CacheSharingConfig { branch: Some(branch.into()), ..config.clone() };
            RunScope::resolve(None, None, &config)
        };
        let config = CacheSharingConfig {
            protected_branches: vec!["release/1.x".into()],
            ..CacheSharingConfig::default()
        };
        for branch in ["main", "release/1.x"] {
            let scope = on(branch, &config);
            assert_scope(
                &scope,
                (Some(branch), None, "local", Stores::No),
                &["protected"],
                &["local", "protected"],
            );
        }
        let scope = on("feat", &config);
        assert_scope(
            &scope,
            (Some("feat"), None, "local", Stores::No),
            &["protected", "shared:feat"],
            &["local", "protected", "shared:feat"],
        );
        assert_eq!(scope.own_partition(), None);
        // A base that config names counts if it isn't protected.
        let based =
            |base: &str| CacheSharingConfig { base_branch: Some(base.into()), ..config.clone() };
        assert_eq!(
            on("feat", &based("below")).accepted_remote(),
            [
                Accept::Partition(Partition::Protected),
                Accept::Partition(shared("feat")),
                Accept::Partition(shared("below")),
            ]
        );
        assert_eq!(
            on("feat", &based("release/1.x")).accepted_remote(),
            [Accept::Partition(Partition::Protected), Accept::Partition(shared("feat"))]
        );

        let lenient = CacheSharingConfig { accept_shared_results: true, ..config };
        assert_scope(
            &on("main", &lenient),
            (Some("main"), None, "local", Stores::No),
            &["protected", "shared:*"],
            &["local", "protected", "shared:*"],
        );
        // The setting is for protected refs alone.
        assert_eq!(on("feat", &lenient).accepted_remote(), scope.accepted_remote());
    }

    /// An index entry counts as stored for a run's lineage if it is in
    /// `protected` or in the run's own partition.
    #[test]
    fn an_index_entry_counts_in_protected_and_in_the_runs_own_partition() {
        let config = CacheSharingConfig::default();
        let stacked = resolve(&pull_request("stacked", "feature"), &config);
        assert!(stacked.lists(Some(&Partition::Protected)));
        assert!(stacked.lists(Some(&shared("stacked"))));
        assert!(!stacked.lists(Some(&shared("feature"))));
        assert!(!stacked.lists(Some(&queue(COMMIT))));

        // The push that follows a merge queue copies what the queue listed.
        let push = resolve(&github("push", "refs/heads/main"), &config);
        assert!(push.lists(Some(&Partition::Protected)));
        assert!(!push.lists(Some(&queue(COMMIT))));

        // A server of version 1 states no partition, and a run outside
        // GitHub Actions doesn't know its own: every entry counts.
        assert!(stacked.lists(None));
        let developer = RunScope::resolve(None, None, &config);
        assert!(developer.lists(Some(&shared("feature"))));
    }

    /// A run endorses a result from a partition it names, other than
    /// `protected` and its own.
    #[test]
    fn a_run_endorses_what_its_base_or_its_queue_built() {
        let config = CacheSharingConfig::default();
        let stacked = resolve(&pull_request("stacked", "feature"), &config);
        assert!(stacked.endorses(Some(&shared("feature"))));
        assert!(!stacked.endorses(Some(&shared("stacked"))));
        assert!(!stacked.endorses(Some(&Partition::Protected)));
        // A partition the run doesn't name, and a server that states none.
        assert!(!stacked.endorses(Some(&shared("other"))));
        assert!(!stacked.endorses(None));

        let push = resolve(&github("push", "refs/heads/main"), &config);
        assert!(push.endorses(Some(&queue(COMMIT))));
        assert!(!push.endorses(Some(&queue("another"))));
        assert!(!push.endorses(Some(&Partition::Protected)));
        let queued = resolve(
            &github("merge_group", "refs/heads/gh-readonly-queue/main/pr-12-5aeb9d01"),
            &config,
        );
        assert!(!queued.endorses(Some(&queue(COMMIT))));

        // A result accepted as one of every `shared` partition stays where
        // it is: on a pull request, and on a protected branch.
        let trusting = CacheSharingConfig { trust_all_branches: true, ..config.clone() };
        assert!(
            !resolve(&pull_request("stacked", "feature"), &trusting)
                .endorses(Some(&shared("feature")))
        );
        let lenient = CacheSharingConfig { accept_shared_results: true, ..config.clone() };
        let push = resolve(&github("push", "refs/heads/main"), &lenient);
        assert!(!push.endorses(Some(&shared("feature"))));
        assert!(push.endorses(Some(&queue(COMMIT))));

        // A run that stores nothing endorses nothing: another branch in CI,
        // and a developer machine.
        let branch = resolve(&github("push", "refs/heads/feat"), &config);
        assert!(!branch.endorses(Some(&shared("feat"))));
        let developer = RunScope::resolve(
            None,
            None,
            &CacheSharingConfig {
                branch: Some("stacked".into()),
                base_branch: Some("feature".into()),
                ..config
            },
        );
        assert!(!developer.endorses(Some(&shared("feature"))));
    }

    /// A workspace outside a repository knows no branch and reads `main`'s
    /// index, so a machine that only restores still finds what CI stored.
    #[test]
    fn a_run_outside_a_repository_reads_the_main_index() {
        let scope = RunScope::resolve(None, None, &CacheSharingConfig::default());
        assert_scope(
            &scope,
            (None, None, "local", Stores::No),
            &["protected"],
            &["local", "protected"],
        );
        assert_eq!(scope.read_lineages(), [Str::from(NO_BRANCH_LINEAGE), Str::from("main")]);
    }

    #[test]
    fn a_github_job_is_read_from_its_environment() {
        let dir = tempfile::tempdir().unwrap();
        let event = dir.path().join("event.json");
        std::fs::write(&event, r#"{"repository": {"default_branch": "trunk"}}"#).unwrap();
        let event = event.to_str().unwrap().to_owned();
        let env = |name: &str| {
            Some(Str::from(match name {
                "GITHUB_ACTIONS" => "true",
                "GITHUB_EVENT_NAME" => "pull_request",
                "GITHUB_REF" => "refs/pull/7/merge",
                "GITHUB_HEAD_REF" => "feat",
                "GITHUB_BASE_REF" => "trunk",
                "GITHUB_EVENT_PATH" => event.as_str(),
                "GITHUB_SHA" => "5aeb9d01",
                "GITHUB_RUN_ID" => "",
                _ => return None,
            }))
        };
        let run = GithubRun::from_env(env).unwrap();
        assert_eq!(
            run,
            GithubRun {
                event: "pull_request".into(),
                git_ref: "refs/pull/7/merge".into(),
                head_ref: Some("feat".into()),
                base_ref: Some("trunk".into()),
                default_branch: Some("trunk".into()),
                commit: Some("5aeb9d01".into()),
                run_id: None,
            }
        );
        assert_eq!(GithubRun::from_env(|_| None), None);
    }

    /// No branch can have the name of the lineage that runs without one
    /// share: a ref name holds no space.
    #[test]
    fn no_branch_has_the_lineage_of_runs_without_one() {
        assert!(NO_BRANCH_LINEAGE.contains(' '));
    }
}
