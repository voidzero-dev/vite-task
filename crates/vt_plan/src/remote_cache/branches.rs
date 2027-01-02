//! The branches whose results in the remote cache a `vp run` level reads, and
//! the one it stores its own under:
//!
//! | Branch  | On GitHub Actions                                         | Otherwise, in git        |
//! | ------- | --------------------------------------------------------- | ------------------------ |
//! | own     | `GITHUB_HEAD_REF` in a pull request, or `GITHUB_REF_NAME` | `HEAD`                   |
//! | base    | `GITHUB_BASE_REF`                                         | none                     |
//! | default | `repository.default_branch` in the event, or `main`       | `origin/HEAD`, or `main` |
//!
//! Git's files are read directly, since `git` may not be installed.

use std::{ffi::OsStr, fs, sync::Arc};

use rustc_hash::FxHashMap;
use serde::Serialize;
use serde_json::Value;
use vt_casefold::EnvName;
use vt_path::{AbsolutePath, AbsolutePathBuf};
use vt_str::Str;

use super::env_value;

/// The branches that a `vp run` level uses in the remote cache.
pub(super) struct Branches {
    /// See `ResolvedRemoteCacheConfig::branches`.
    pub read: Arc<[Str]>,
    /// The branch to store results under, or why there's none.
    pub write: Result<Str, NoUploadBranch>,
}

/// Why a run stores nothing. Such a run still reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, thiserror::Error)]
#[serde(rename_all = "kebab-case")]
pub enum NoUploadBranch {
    /// For example, `HEAD` is detached, or a tag was pushed.
    #[error("the run isn't on a branch")]
    NotOnBranch,
    /// The branch in `HEAD` may not be what the CI job builds: its script may
    /// have checked out the default branch and merged a pull request into it.
    #[error("on CI, only GitHub Actions can upload")]
    UnsupportedCi,
    /// Other events, such as `workflow_run` and `issue_comment`, run on the
    /// default branch, but often build the code of a pull request.
    #[error("on GitHub Actions, only `push` and `pull_request` workflows can upload")]
    OtherEvent,
    /// Its results would be stored under the default branch, although it builds
    /// something else. A fork's head can have the name of the default branch.
    #[error("the pull request comes from a fork or from the default branch")]
    PullRequestHead,
    /// Without the event, a pull request from a fork can't be told apart.
    #[error("the event file in GITHUB_EVENT_PATH can't be read")]
    UnreadableEvent,
}

impl Branches {
    fn new(
        own: Option<Str>,
        base: Option<Str>,
        default: Str,
        write: Result<Str, NoUploadBranch>,
    ) -> Self {
        let mut read = Vec::with_capacity(3);
        for branch in [own, base, Some(default)].into_iter().flatten() {
            if !read.contains(&branch) {
                read.push(branch);
            }
        }
        Self { read: read.into(), write }
    }
}

/// The default branch if nothing names it.
const DEFAULT_BRANCH: &str = "main";

/// Resolves the branches from the envs visible at the `vp run` level, and
/// outside GitHub Actions from the repository that `workspace_path` is in.
pub(super) fn resolve(
    envs: &FxHashMap<EnvName<Arc<OsStr>>, Arc<OsStr>>,
    workspace_path: &AbsolutePath,
) -> Branches {
    if env_value(envs, "GITHUB_ACTIONS").is_some() {
        return github_branches(envs);
    }
    let (own, default) = git_branches(workspace_path);
    // `CI=false` is how a developer says that a run isn't on CI.
    let write = if env_value(envs, "CI").is_some_and(|value| &**value != "false") {
        Err(NoUploadBranch::UnsupportedCi)
    } else {
        own.clone().ok_or(NoUploadBranch::NotOnBranch)
    };
    let default = default.unwrap_or_else(|| Str::from(DEFAULT_BRANCH));
    Branches::new(own, None, default, write)
}

fn github_branches(envs: &FxHashMap<EnvName<Arc<OsStr>>, Arc<OsStr>>) -> Branches {
    let env = |name| env_value(envs, name).and_then(|value| value.to_str()).map(Str::from);
    // The payload of the event that started the workflow, or `null` if it
    // can't be read.
    let event: Value = env_value(envs, "GITHUB_EVENT_PATH")
        .and_then(|path| fs::read(&**path).ok())
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default();

    let default = event
        .pointer("/repository/default_branch")
        .and_then(Value::as_str)
        .filter(|branch| !branch.is_empty())
        .map_or_else(|| Str::from(DEFAULT_BRANCH), Str::from);

    let pull_request_head = env("GITHUB_HEAD_REF");
    let own = match (&pull_request_head, event.pointer("/repository/id")) {
        (Some(_), None) => Err(NoUploadBranch::UnreadableEvent),
        // `GITHUB_HEAD_REF` doesn't name the repository that the branch is in.
        // `head.repo` is `null` once a fork is deleted.
        (Some(head), id) if event.pointer("/pull_request/head/repo/id") == id => Ok(head.clone()),
        (Some(_), Some(_)) => Err(NoUploadBranch::PullRequestHead),
        // For a tag, `GITHUB_REF_NAME` is the tag.
        (None, _) => env("GITHUB_REF_NAME")
            .filter(|_| env("GITHUB_REF_TYPE").is_some_and(|ref_type| ref_type == "branch"))
            .ok_or(NoUploadBranch::NotOnBranch),
    };
    // Only in these runs is what they build known to belong to their own branch.
    let write = match (env("GITHUB_EVENT_NAME").as_deref(), &own) {
        (Some("push"), _) => own.clone(),
        // The run builds the merge into another branch.
        (Some("pull_request"), Ok(head)) if *head == default => {
            Err(NoUploadBranch::PullRequestHead)
        }
        (Some("pull_request"), _) if pull_request_head.is_some() => own.clone(),
        _ => Err(NoUploadBranch::OtherEvent),
    };
    Branches::new(own.ok(), env("GITHUB_BASE_REF"), default, write)
}

/// The branch that is checked out in the repository `workspace_path` is in,
/// and the default branch of its remote `origin`.
fn git_branches(workspace_path: &AbsolutePath) -> (Option<Str>, Option<Str>) {
    let Some(git_dir) = find_git_dir(workspace_path) else {
        return (None, None);
    };
    // A worktree has its own `HEAD` and shares the other refs.
    let common_dir = fs::read_to_string(git_dir.join("commondir"))
        .map_or_else(|_| git_dir.clone(), |path| git_dir.join(path.trim()));
    (
        symbolic_ref(&git_dir.join("HEAD"), "refs/heads/"),
        symbolic_ref(&common_dir.join("refs/remotes/origin/HEAD"), "refs/remotes/origin/"),
    )
}

/// The git directory of the closest repository that contains `path`.
fn find_git_dir(path: &AbsolutePath) -> Option<AbsolutePathBuf> {
    let mut dir = Some(path);
    while let Some(current) = dir {
        let dot_git = current.join(".git");
        // In a worktree or a submodule, `.git` is a file with the path. If that
        // is broken, a repository further up isn't the one checked out here.
        if let Ok(link) = fs::read_to_string(&dot_git) {
            return Some(current.join(link.strip_prefix("gitdir:")?.trim()));
        }
        // Like git, skip a directory that isn't a repository.
        if dot_git.join("HEAD").as_path().is_file() {
            return Some(dot_git);
        }
        dir = current.parent();
    }
    None
}

/// The branch that the symbolic ref in the file at `path` names, without
/// `prefix`. None if it holds a commit, as a detached `HEAD` does.
fn symbolic_ref(path: &AbsolutePath, prefix: &str) -> Option<Str> {
    let contents = fs::read_to_string(path).ok()?;
    let branch = contents.strip_prefix("ref:")?.trim().strip_prefix(prefix)?;
    // With the reftable format, `HEAD` is a placeholder with this name.
    (!branch.is_empty() && branch != ".invalid").then(|| Str::from(branch))
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use tempfile::TempDir;

    use super::*;

    const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567\n";

    /// A temporary directory with `files`, which are paths and contents.
    fn dir_with(files: &[(&str, &str)]) -> (TempDir, AbsolutePathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let root = AbsolutePathBuf::new(dir.path().to_path_buf()).unwrap();
        for (path, contents) in files {
            let path = root.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, contents).unwrap();
        }
        (dir, root)
    }

    /// The branches of a run with `envs` in `workspace`.
    fn resolve_in(workspace: &AbsolutePath, envs: &[(&str, &str)]) -> Branches {
        let envs = envs
            .iter()
            .map(|(name, value)| {
                (EnvName::new(Arc::from(OsStr::new(name))), Arc::from(OsStr::new(value)))
            })
            .collect();
        resolve(&envs, workspace)
    }

    /// The branches of a GitHub Actions job with `envs`, whose event file has
    /// the contents `event`, or is missing.
    fn github(envs: &[(&str, &str)], event: Option<&str>) -> Branches {
        // The repository's own `HEAD` never matters on GitHub Actions.
        let (_dir, root) = dir_with(&[(".git/HEAD", "ref: refs/heads/checked-out\n")]);
        let event_path = root.join("event.json");
        if let Some(event) = event {
            fs::write(&event_path, event).unwrap();
        }
        let mut envs = envs.to_vec();
        envs.push(("GITHUB_ACTIONS", "true"));
        envs.push(("CI", "true"));
        envs.push(("GITHUB_EVENT_PATH", event_path.as_path().to_str().unwrap()));
        resolve_in(&root, &envs)
    }

    /// The event file of a run in the repository 1, whose default branch is
    /// `trunk`.
    const EVENT: &str = r#"{ "repository": { "id": 1, "default_branch": "trunk" } }"#;

    /// The envs of a job for `event` that runs on the branch `branch`.
    fn on_branch<'a>(event: &'a str, branch: &'a str) -> [(&'a str, &'a str); 5] {
        [
            ("GITHUB_EVENT_NAME", event),
            // GitHub sets the variables of pull requests to nothing.
            ("GITHUB_HEAD_REF", ""),
            ("GITHUB_BASE_REF", ""),
            ("GITHUB_REF_TYPE", "branch"),
            ("GITHUB_REF_NAME", branch),
        ]
    }

    /// The envs of a job for a pull request from `head` into `base`.
    fn pull_request<'a>(head: &'a str, base: &'a str) -> [(&'a str, &'a str); 5] {
        [
            ("GITHUB_EVENT_NAME", "pull_request"),
            ("GITHUB_HEAD_REF", head),
            ("GITHUB_BASE_REF", base),
            ("GITHUB_REF_TYPE", "branch"),
            ("GITHUB_REF_NAME", "1/merge"),
        ]
    }

    /// The event file of a pull request whose head repository is `head`.
    fn pull_request_event(head: &Value) -> Str {
        let event = json!({
            "repository": { "id": 1, "default_branch": "trunk" },
            "pull_request": { "head": { "repo": head } },
        });
        vt_str::format!("{event}")
    }

    #[track_caller]
    fn assert_branches(branches: &Branches, read: &[&str], write: Result<&str, NoUploadBranch>) {
        assert_eq!(branches.read.iter().map(Str::as_str).collect::<Vec<_>>(), read);
        assert_eq!(branches.write.as_ref().map(Str::as_str).map_err(|reason| *reason), write);
    }

    #[test]
    fn github_push() {
        let on = |branch| github(&on_branch("push", branch), Some(EVENT));
        assert_branches(&on("feat/login"), &["feat/login", "trunk"], Ok("feat/login"));
        assert_branches(&on("trunk"), &["trunk"], Ok("trunk"));
    }

    #[test]
    fn github_push_of_a_tag() {
        let envs =
            [("GITHUB_EVENT_NAME", "push"), ("GITHUB_REF_TYPE", "tag"), ("GITHUB_REF_NAME", "v1")];
        assert_branches(&github(&envs, Some(EVENT)), &["trunk"], Err(NoUploadBranch::NotOnBranch));
    }

    #[test]
    fn github_push_whose_event_does_not_name_the_default_branch() {
        for event in [None, Some(""), Some("{"), Some("{}")] {
            let branches = github(&on_branch("push", "feat"), event);
            assert_branches(&branches, &["feat", "main"], Ok("feat"));
        }
    }

    #[test]
    fn github_pull_request() {
        let event = pull_request_event(&json!({ "id": 1 }));
        let run = |head, base| github(&pull_request(head, base), Some(&event));
        assert_branches(&run("feat", "trunk"), &["feat", "trunk"], Ok("feat"));
        // A stacked pull request.
        assert_branches(&run("feat", "base"), &["feat", "base", "trunk"], Ok("feat"));
        // It builds the merge into `release`, not `trunk`.
        assert_branches(
            &run("trunk", "release"),
            &["trunk", "release"],
            Err(NoUploadBranch::PullRequestHead),
        );
    }

    #[test]
    fn github_pull_request_from_a_fork() {
        for fork in [json!({ "id": 2 }), Value::Null] {
            let event = pull_request_event(&fork);
            for head in ["feat", "trunk"] {
                assert_branches(
                    &github(&pull_request(head, "base"), Some(&event)),
                    &["base", "trunk"],
                    Err(NoUploadBranch::PullRequestHead),
                );
            }
        }
    }

    #[test]
    fn github_pull_request_without_its_event() {
        for event in [None, Some("{"), Some("{}")] {
            assert_branches(
                &github(&pull_request("main", "base"), event),
                &["base", "main"],
                Err(NoUploadBranch::UnreadableEvent),
            );
        }
    }

    #[test]
    fn other_github_events_only_read() {
        for event in ["workflow_run", "issue_comment", "repository_dispatch", "schedule", ""] {
            let branches = github(&on_branch(event, "trunk"), Some(EVENT));
            assert_branches(&branches, &["trunk"], Err(NoUploadBranch::OtherEvent));
        }
        for (event, branch) in
            [("workflow_dispatch", "feat"), ("merge_group", "gh-readonly-queue/trunk/pr-1-0123456")]
        {
            let branches = github(&on_branch(event, branch), Some(EVENT));
            assert_branches(&branches, &[branch, "trunk"], Err(NoUploadBranch::OtherEvent));
        }
        let mut envs = pull_request("feat", "trunk");
        envs[0].1 = "pull_request_target";
        let branches = github(&envs, Some(&pull_request_event(&json!({ "id": 1 }))));
        assert_branches(&branches, &["feat", "trunk"], Err(NoUploadBranch::OtherEvent));
    }

    #[test]
    fn git_branch() {
        for (head, branch) in
            [("ref: refs/heads/feat\n", "feat"), ("ref: refs/heads/feat/a/b\n", "feat/a/b")]
        {
            let (_dir, root) = dir_with(&[
                (".git/HEAD", head),
                (".git/refs/remotes/origin/HEAD", "ref: refs/remotes/origin/trunk\n"),
            ]);
            assert_branches(&resolve_in(&root, &[]), &[branch, "trunk"], Ok(branch));
        }
    }

    #[test]
    fn git_branch_without_a_default_branch() {
        let (_dir, root) = dir_with(&[(".git/HEAD", "ref: refs/heads/feat\n")]);
        assert_branches(&resolve_in(&root, &[]), &["feat", "main"], Ok("feat"));
    }

    #[test]
    fn git_head_without_a_branch() {
        // The second one is the placeholder of the reftable format.
        for head in [COMMIT, "ref: refs/heads/.invalid\n"] {
            let (_dir, root) = dir_with(&[
                (".git/HEAD", head),
                (".git/refs/remotes/origin/HEAD", "ref: refs/remotes/origin/trunk\n"),
            ]);
            assert_branches(&resolve_in(&root, &[]), &["trunk"], Err(NoUploadBranch::NotOnBranch));
        }
    }

    #[test]
    fn git_worktree() {
        let (_dir, root) = dir_with(&[
            ("repo/.git/HEAD", "ref: refs/heads/other\n"),
            ("repo/.git/refs/remotes/origin/HEAD", "ref: refs/remotes/origin/trunk\n"),
            ("repo/.git/worktrees/tree/HEAD", "ref: refs/heads/feat\n"),
            ("repo/.git/worktrees/tree/commondir", "../..\n"),
            ("relative/.git", "gitdir: ../repo/.git/worktrees/tree\n"),
        ]);
        let git_dir = root.join("repo/.git/worktrees/tree");
        fs::create_dir(root.join("absolute")).unwrap();
        fs::write(
            root.join("absolute/.git"),
            vt_str::format!("gitdir: {}\n", git_dir.as_path().display()).as_str(),
        )
        .unwrap();
        for worktree in ["relative", "absolute"] {
            let branches = resolve_in(&root.join(worktree), &[]);
            assert_branches(&branches, &["feat", "trunk"], Ok("feat"));
        }
    }

    #[test]
    fn git_submodule() {
        let (_dir, root) = dir_with(&[
            (".git/HEAD", "ref: refs/heads/other\n"),
            (".git/modules/sub/HEAD", "ref: refs/heads/feat\n"),
            (".git/modules/sub/refs/remotes/origin/HEAD", "ref: refs/remotes/origin/trunk\n"),
            ("sub/.git", "gitdir: ../.git/modules/sub\n"),
        ]);
        assert_branches(&resolve_in(&root.join("sub"), &[]), &["feat", "trunk"], Ok("feat"));
    }

    #[test]
    fn workspace_below_the_root_of_the_repository() {
        let (_dir, root) = dir_with(&[
            (".git/HEAD", "ref: refs/heads/feat\n"),
            // Not a repository.
            ("a/.git/other", ""),
            ("a/b/package.json", "{}"),
        ]);
        assert_branches(&resolve_in(&root.join("a/b"), &[]), &["feat", "main"], Ok("feat"));
    }

    #[test]
    fn no_repository() {
        // A worktree whose repository is gone isn't part of the one around it.
        let (_dir, root) = dir_with(&[
            (".git/HEAD", "ref: refs/heads/other\n"),
            ("tree/.git", "gitdir: ../gone/.git/worktrees/tree\n"),
        ]);
        assert_branches(
            &resolve_in(&root.join("tree"), &[]),
            &["main"],
            Err(NoUploadBranch::NotOnBranch),
        );
    }

    #[test]
    fn ci_set_to_false_is_not_ci() {
        let (_dir, root) = dir_with(&[(".git/HEAD", "ref: refs/heads/feat\n")]);
        let branches = resolve_in(&root, &[("CI", "false")]);
        assert_branches(&branches, &["feat", "main"], Ok("feat"));
    }

    #[test]
    fn other_ci_systems_only_read() {
        for (head, read) in
            [("ref: refs/heads/feat\n", ["feat", "main"].as_slice()), (COMMIT, &["main"])]
        {
            let (_dir, root) = dir_with(&[(".git/HEAD", head)]);
            assert_branches(
                &resolve_in(&root, &[("CI", "true"), ("GITHUB_ACTIONS", "")]),
                read,
                Err(NoUploadBranch::UnsupportedCi),
            );
        }
    }
}
