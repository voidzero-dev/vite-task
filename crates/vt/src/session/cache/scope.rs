//! What a run reads and writes in the cache: the two labels that keep runs
//! apart.
//!
//! - **Lineage** is the branch a run belongs to. It decides which selector
//!   lists the run reads and writes, and the run hashes it into their keys.
//! - **Trust class** decides whose results the run accepts. A remote cache's
//!   server assigns `protected` or `shared` to each entry from the
//!   credentials of the run that stored it, and a fetch names the classes it
//!   accepts.

use std::{ffi::OsStr, io::Read as _, sync::Arc};

use rustc_hash::FxHashMap;
use vt_casefold::EnvName;
use vt_graph::config::CacheSharingConfig;
use vt_path::AbsolutePath;
use vt_remote_cache::Class;
use vt_str::Str;

use super::{
    git::GitRepository,
    model::{Origin, TrustClass},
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

/// Which servers take the stores of a run that authenticates them with a
/// GitHub Actions token, going by the reference server's write policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stores {
    /// None: the policy rejects the run's token.
    No,
    /// Servers of protocol version 2 and later. They keep the entries of a
    /// pull request apart from a protected branch's. A version 1 server
    /// would hand them to every reader, and rejects a merge queue's token.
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
    /// What the results the run builds count as in the local store.
    pub produces: TrustClass,
    /// Whether the run accepts `shared` results. Every run accepts
    /// `protected` ones, and the `local` ones if it produces them.
    pub accepts_shared: bool,
    /// Which servers' write policy accepts this run's stores.
    pub stores: Stores,
    /// The commit the run builds, if the run knows it.
    pub commit: Option<Str>,
    /// The CI run, if this is a CI job.
    pub ci_run: Option<Str>,
}

impl RunScope {
    /// A run on a developer machine that knows no branch.
    #[cfg(test)]
    #[must_use]
    pub const fn developer() -> Self {
        Self {
            lineage: None,
            base: None,
            default_branch: None,
            produces: TrustClass::Local,
            accepts_shared: true,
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
    /// | Run                                              | Produces    | Accepts                        | Stores       |
    /// | ------------------------------------------------ | ----------- | ------------------------------ | ------------ |
    /// | Push to a protected branch                       | `protected` | `protected`                    | Yes          |
    /// | The merge queue of a protected branch            | `protected` | `protected`                    | Version 2    |
    /// | Any other run on a protected branch, or on a tag | `shared`    | `protected`                    | No           |
    /// | Pull request                                     | `shared`    | `protected`, `shared`          | Version 2    |
    /// | A run on any other branch                        | `shared`    | `protected`, `shared`          | No           |
    /// | Outside GitHub Actions, on a protected branch    | `local`     | `local`, `protected`           | Not known    |
    /// | Outside GitHub Actions, anywhere else            | `local`     | `local`, `protected`, `shared` | Not known    |
    ///
    /// The protected branches are the default branch and those `config`
    /// names. With `accept_shared_results`, the rows that accept no `shared`
    /// results accept them too. "Stores" is which servers' write policy
    /// accepts the job's token, see [`Stores`]. Outside GitHub Actions the
    /// run has no such token, and the remote cache's `access` decides.
    ///
    /// What a run accepts follows its ref, whatever started it. What it
    /// produces follows the event: `pull_request_target` runs on the default
    /// branch's ref and can build a pull request's code.
    ///
    /// "Produces" is the class of the results the run builds in the local
    /// store. In a remote cache the server assigns the class.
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
            produces: TrustClass::Shared,
            accepts_shared: true,
            stores: Stores::No,
            commit: None,
            ci_run: None,
            default_branch: None,
        };
        if let Some(github) = github {
            scope.commit.clone_from(&github.commit);
            scope.ci_run.clone_from(&github.run_id);
            let branch = github.branch();
            let queue_target = branch.and_then(merge_queue_target);
            match (github.event.as_str(), branch) {
                ("pull_request", _) => {
                    scope.lineage.clone_from(&github.head_ref);
                    scope.base.clone_from(&github.base_ref);
                    scope.stores = Stores::Version2;
                }
                ("merge_group", _) if queue_target.is_some() => {
                    // The run builds the commit that becomes the target
                    // branch's head, so it counts as a push to it. A server
                    // takes the stores of a protected branch's queue alone.
                    let target = queue_target.unwrap_or_default();
                    scope.lineage = Some(Str::from(target));
                    if is_protected(target) {
                        scope.produces = TrustClass::Protected;
                        scope.accepts_shared = config.accept_shared_results;
                        scope.stores = Stores::Version2;
                    }
                }
                (event, Some(branch)) => {
                    scope.lineage = Some(Str::from(branch));
                    if is_protected(branch) {
                        scope.accepts_shared = config.accept_shared_results;
                        if event == "push" {
                            scope.produces = TrustClass::Protected;
                            scope.stores = Stores::Any;
                        }
                    }
                }
                (_, None) if github.git_ref.starts_with("refs/tags/") => {
                    scope.accepts_shared = config.accept_shared_results;
                }
                (_, None) => {}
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
            scope.produces = TrustClass::Local;
            if scope.lineage.as_deref().is_some_and(is_protected) {
                scope.accepts_shared = config.accept_shared_results;
            }
        }
        scope.default_branch = Some(default_branch);
        scope
    }

    /// The classes whose results the run accepts from the local store, in
    /// the order a lookup tries them.
    #[must_use]
    pub const fn accepted(&self) -> &'static [TrustClass] {
        match (matches!(self.produces, TrustClass::Local), self.accepts_shared) {
            (true, true) => &[TrustClass::Local, TrustClass::Protected, TrustClass::Shared],
            (true, false) => &[TrustClass::Local, TrustClass::Protected],
            (false, true) => &[TrustClass::Protected, TrustClass::Shared],
            (false, false) => &[TrustClass::Protected],
        }
    }

    /// The classes a fetch from a remote cache names: those whose entries
    /// the run accepts, `protected` first.
    #[must_use]
    pub const fn accepted_remote(&self) -> &'static [Class] {
        if self.accepts_shared { &[Class::Protected, Class::Shared] } else { &[Class::Protected] }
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

    /// (lineage, base, produces, accepts shared, stores)
    type Row<'a> = (Option<&'a str>, Option<&'a str>, TrustClass, bool, Stores);

    fn row(scope: &RunScope) -> Row<'_> {
        (
            scope.lineage.as_deref(),
            scope.base.as_deref(),
            scope.produces,
            scope.accepts_shared,
            scope.stores,
        )
    }

    const PROTECTED: TrustClass = TrustClass::Protected;
    const SHARED: TrustClass = TrustClass::Shared;
    const LOCAL: TrustClass = TrustClass::Local;

    #[test]
    fn a_push_to_the_default_branch_is_protected() {
        let scope = resolve(&github("push", "refs/heads/main"), &CacheSharingConfig::default());
        assert_eq!(row(&scope), (Some("main"), None, PROTECTED, false, Stores::Any));
        assert_eq!(scope.read_lineages(), [Str::from("main")]);
        assert_eq!(scope.accepted(), [PROTECTED]);
        assert_eq!(scope.accepted_remote(), [Class::Protected]);
        assert_eq!(scope.origin().commit.as_deref(), Some("5aeb9d01"));
        assert_eq!(scope.origin().ci_run.as_deref(), Some("42"));
    }

    /// A merge queue's run builds the commit that becomes its target's head.
    /// A version 1 server rejects its token.
    #[test]
    fn a_merge_queue_run_counts_as_a_push_to_its_target() {
        let config = CacheSharingConfig::default();
        let queue = |target: &str| {
            github(
                "merge_group",
                &vt_str::format!("refs/heads/gh-readonly-queue/{target}/pr-12-5aeb9d01"),
            )
        };
        assert_eq!(
            row(&resolve(&queue("main"), &config)),
            (Some("main"), None, PROTECTED, false, Stores::Version2)
        );
        // No server takes the stores of another branch's queue.
        assert_eq!(
            row(&resolve(&queue("feat/stack"), &config)),
            (Some("feat/stack"), None, SHARED, true, Stores::No)
        );
    }

    #[test]
    fn a_pull_request_shares_with_its_base_and_the_default_branch() {
        let run = GithubRun {
            head_ref: Some("feat-b".into()),
            base_ref: Some("feat-a".into()),
            ..github("pull_request", "refs/pull/7/merge")
        };
        let scope = resolve(&run, &CacheSharingConfig::default());
        // A version 1 server would hand a pull request's entries to every
        // reader.
        assert_eq!(row(&scope), (Some("feat-b"), Some("feat-a"), SHARED, true, Stores::Version2));
        assert_eq!(
            scope.read_lineages(),
            [Str::from("feat-b"), Str::from("feat-a"), Str::from("main")]
        );
        assert_eq!(scope.accepted(), [PROTECTED, SHARED]);
        assert_eq!(scope.accepted_remote(), [Class::Protected, Class::Shared]);
    }

    /// A scheduled or manual run on the default branch, `pull_request_target`
    /// and a run on a tag restore what pushes built, and store nothing.
    #[test]
    fn other_runs_on_protected_refs_read_protected_results() {
        let config = CacheSharingConfig::default();
        for event in ["schedule", "workflow_dispatch", "pull_request_target"] {
            let scope = resolve(&github(event, "refs/heads/main"), &config);
            assert_eq!(row(&scope), (Some("main"), None, SHARED, false, Stores::No), "{event}");
        }
        for event in ["push", "release"] {
            let scope = resolve(&github(event, "refs/tags/v1.0.0"), &config);
            assert_eq!(row(&scope), (None, None, SHARED, false, Stores::No), "{event}");
            // A run without a branch reads the index such runs share, and
            // the default branch's.
            assert_eq!(scope.read_lineages(), [Str::from(NO_BRANCH_LINEAGE), Str::from("main")]);
        }
    }

    #[test]
    fn a_run_on_another_branch_reads_everything_and_stores_nothing() {
        let config = CacheSharingConfig::default();
        for event in ["push", "workflow_dispatch"] {
            let scope = resolve(&github(event, "refs/heads/feat"), &config);
            assert_eq!(row(&scope), (Some("feat"), None, SHARED, true, Stores::No), "{event}");
        }
    }

    #[test]
    fn config_names_protected_branches_and_lets_them_accept_shared_results() {
        let config = CacheSharingConfig {
            protected_branches: vec!["release/1.x".into()],
            accept_shared_results: true,
            ..CacheSharingConfig::default()
        };
        let scope = resolve(&github("push", "refs/heads/release/1.x"), &config);
        assert_eq!(row(&scope), (Some("release/1.x"), None, PROTECTED, true, Stores::Any));
        assert_eq!(scope.read_lineages(), [Str::from("release/1.x"), Str::from("main")]);
        // What the default branch produces doesn't change.
        let scope = resolve(&github("push", "refs/heads/main"), &config);
        assert_eq!(row(&scope), (Some("main"), None, PROTECTED, true, Stores::Any));
        let scope = resolve(&github("schedule", "refs/heads/main"), &config);
        assert_eq!(row(&scope), (Some("main"), None, SHARED, true, Stores::No));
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
        assert_eq!(row(&scope), (Some("mr-7"), Some("develop"), LOCAL, true, Stores::No));
        assert_eq!(scope.default_branch.as_deref(), Some("trunk"));
        // A push to the branch config calls the default is protected.
        let scope = resolve(
            &github("push", "refs/heads/trunk"),
            &CacheSharingConfig { branch: None, base_branch: None, ..config },
        );
        assert_eq!(row(&scope), (Some("trunk"), None, PROTECTED, false, Stores::Any));
    }

    /// Outside GitHub Actions nothing says what started a run, so its branch
    /// decides what it accepts from the remote cache: on a protected branch,
    /// no pull request's result. What the machine built itself is `local`,
    /// which it accepts on every branch.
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
            assert_eq!(row(&scope), (Some(branch), None, LOCAL, false, Stores::No));
            assert_eq!(scope.accepted(), [LOCAL, PROTECTED]);
            assert_eq!(scope.accepted_remote(), [Class::Protected]);
        }
        let scope = on("feat", &config);
        assert_eq!(row(&scope), (Some("feat"), None, LOCAL, true, Stores::No));
        assert_eq!(scope.accepted(), [LOCAL, PROTECTED, SHARED]);
        assert_eq!(scope.accepted_remote(), [Class::Protected, Class::Shared]);

        let lenient = CacheSharingConfig { accept_shared_results: true, ..config };
        assert_eq!(on("main", &lenient).accepted(), [LOCAL, PROTECTED, SHARED]);
    }

    /// A workspace outside a repository knows no branch and reads `main`'s
    /// index, so a machine that only restores still finds what CI stored.
    #[test]
    fn a_run_outside_a_repository_reads_the_main_index() {
        let scope = RunScope::resolve(None, None, &CacheSharingConfig::default());
        assert_eq!(row(&scope), (None, None, LOCAL, true, Stores::No));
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
