//! What a run reads and writes in the cache: the two labels it hashes into
//! record keys.
//!
//! - **Lineage** is the branch a run belongs to. It decides which selector
//!   lists the run reads and writes.
//! - **Trust class** is `protected` or `shared`. It decides whose results the
//!   run accepts.

use std::{ffi::OsStr, io::Read as _, sync::Arc};

use rustc_hash::FxHashMap;
use vt_casefold::EnvName;
use vt_graph::config::CacheSharingConfig;
use vt_path::AbsolutePath;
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

/// The lineages and trust class of one run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunScope {
    /// The run's branch, whose index it writes. `None` on a tag or a
    /// detached commit: such a run writes no index.
    pub lineage: Option<Str>,
    /// The branch a pull request targets.
    pub base: Option<Str>,
    /// The repository's default branch.
    pub default_branch: Option<Str>,
    /// What the run's results count as.
    pub produces: TrustClass,
    /// Whether the run accepts `shared` results. Every run accepts
    /// `protected` ones.
    pub accepts_shared: bool,
    /// Whether the remote cache's write policy accepts this run's stores.
    pub stores: bool,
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
            produces: TrustClass::Shared,
            accepts_shared: true,
            stores: true,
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
    /// | Run                                              | Produces    | Accepts               | Stores |
    /// | ------------------------------------------------ | ----------- | --------------------- | ------ |
    /// | Push to a protected branch, or its merge queue   | `protected` | `protected`           | Yes    |
    /// | Any other run on a protected branch, or on a tag | `shared`    | `protected`           | No     |
    /// | Pull request                                     | `shared`    | `protected`, `shared` | Yes    |
    /// | A run on any other branch                        | `shared`    | `protected`, `shared` | No     |
    /// | Outside GitHub Actions                           | `shared`    | `protected`, `shared` | No     |
    ///
    /// The protected branches are the default branch and those `config`
    /// names. With `accept_shared_results`, the first two rows accept
    /// `shared` results too. "Stores" is whether the reference server's
    /// write policy accepts the job's token.
    ///
    /// What a run accepts follows its ref, whatever started it. What it
    /// produces follows the event: `pull_request_target` runs on the default
    /// branch's ref and can build a pull request's code.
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
            stores: false,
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
                    scope.stores = true;
                }
                ("merge_group", _) if queue_target.is_some() => {
                    // The run builds the commit that becomes the target
                    // branch's head, so it counts as a push to it.
                    let target = queue_target.unwrap_or_default();
                    scope.lineage = Some(Str::from(target));
                    scope.stores = true;
                    if is_protected(target) {
                        scope.produces = TrustClass::Protected;
                        scope.accepts_shared = config.accept_shared_results;
                    }
                }
                (event, Some(branch)) => {
                    scope.lineage = Some(Str::from(branch));
                    if is_protected(branch) {
                        scope.accepts_shared = config.accept_shared_results;
                        if event == "push" {
                            scope.produces = TrustClass::Protected;
                            scope.stores = true;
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
        scope.default_branch = Some(default_branch);
        scope
    }

    /// The classes whose results the run accepts, `protected` first.
    #[must_use]
    pub const fn accepted(&self) -> &'static [TrustClass] {
        if self.accepts_shared {
            &[TrustClass::Protected, TrustClass::Shared]
        } else {
            &[TrustClass::Protected]
        }
    }

    /// The lineages whose index the run reads: its own, its base, and the
    /// default branch, in that order, each once.
    #[must_use]
    pub fn read_lineages(&self) -> Vec<&Str> {
        let mut lineages: Vec<&Str> = Vec::with_capacity(3);
        for lineage in [&self.lineage, &self.base, &self.default_branch].into_iter().flatten() {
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
            trust: self.produces,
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
        assert_eq!(scope.read_lineages(), [&Str::from("feat"), &Str::from("main")]);
        assert!(RunScope::developer().read_lineages().is_empty());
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
    type Row<'a> = (Option<&'a str>, Option<&'a str>, TrustClass, bool, bool);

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

    #[test]
    fn a_push_to_the_default_branch_is_protected() {
        let scope = resolve(&github("push", "refs/heads/main"), &CacheSharingConfig::default());
        assert_eq!(row(&scope), (Some("main"), None, PROTECTED, false, true));
        assert_eq!(scope.read_lineages(), [&Str::from("main")]);
        assert_eq!(scope.origin().commit.as_deref(), Some("5aeb9d01"));
        assert_eq!(scope.origin().ci_run.as_deref(), Some("42"));
    }

    /// A merge queue's run builds the commit that becomes its target's head.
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
            (Some("main"), None, PROTECTED, false, true)
        );
        // The queue of a branch that isn't protected stores `shared` results.
        assert_eq!(
            row(&resolve(&queue("feat/stack"), &config)),
            (Some("feat/stack"), None, SHARED, true, true)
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
        assert_eq!(row(&scope), (Some("feat-b"), Some("feat-a"), SHARED, true, true));
        assert_eq!(
            scope.read_lineages(),
            [&Str::from("feat-b"), &Str::from("feat-a"), &Str::from("main")]
        );
    }

    /// A scheduled or manual run on the default branch, `pull_request_target`
    /// and a run on a tag restore what pushes built, and store nothing.
    #[test]
    fn other_runs_on_protected_refs_read_protected_results() {
        let config = CacheSharingConfig::default();
        for event in ["schedule", "workflow_dispatch", "pull_request_target"] {
            let scope = resolve(&github(event, "refs/heads/main"), &config);
            assert_eq!(row(&scope), (Some("main"), None, SHARED, false, false), "{event}");
        }
        for event in ["push", "release"] {
            let scope = resolve(&github(event, "refs/tags/v1.0.0"), &config);
            assert_eq!(row(&scope), (None, None, SHARED, false, false), "{event}");
            // A run without a branch reads the default branch's index.
            assert_eq!(scope.read_lineages(), [&Str::from("main")]);
        }
    }

    #[test]
    fn a_run_on_another_branch_reads_everything_and_stores_nothing() {
        let config = CacheSharingConfig::default();
        for event in ["push", "workflow_dispatch"] {
            let scope = resolve(&github(event, "refs/heads/feat"), &config);
            assert_eq!(row(&scope), (Some("feat"), None, SHARED, true, false), "{event}");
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
        assert_eq!(row(&scope), (Some("release/1.x"), None, PROTECTED, true, true));
        assert_eq!(scope.read_lineages(), [&Str::from("release/1.x"), &Str::from("main")]);
        // What the default branch produces doesn't change.
        let scope = resolve(&github("push", "refs/heads/main"), &config);
        assert_eq!(row(&scope), (Some("main"), None, PROTECTED, true, true));
        let scope = resolve(&github("schedule", "refs/heads/main"), &config);
        assert_eq!(row(&scope), (Some("main"), None, SHARED, true, false));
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
        assert_eq!(row(&scope), (Some("mr-7"), Some("develop"), SHARED, true, false));
        assert_eq!(scope.default_branch.as_deref(), Some("trunk"));
        // A push to the branch config calls the default is protected.
        let scope = resolve(
            &github("push", "refs/heads/trunk"),
            &CacheSharingConfig { branch: None, base_branch: None, ..config },
        );
        assert_eq!(row(&scope), (Some("trunk"), None, PROTECTED, false, true));
    }

    /// A workspace outside a repository knows no branch and reads `main`'s
    /// index, so a machine that only restores still finds what CI stored.
    #[test]
    fn a_run_outside_a_repository_reads_the_main_index() {
        let scope = RunScope::resolve(None, None, &CacheSharingConfig::default());
        assert_eq!(row(&scope), (None, None, SHARED, true, false));
        assert_eq!(scope.read_lineages(), [&Str::from("main")]);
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

    #[test]
    fn protected_comes_first_among_accepted_classes() {
        let scope = RunScope::developer();
        assert_eq!(scope.accepted(), [TrustClass::Protected, TrustClass::Shared]);
        let strict = RunScope { accepts_shared: false, ..scope };
        assert_eq!(strict.accepted(), [TrustClass::Protected]);
    }
}
