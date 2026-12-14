//! Where a workspace's task cache lives.
//!
//! With a cache directory from the program that embeds the task runner, a
//! repository has one project directory in it, which its worktrees share:
//!
//! ```text
//! <cache>/projects/<name>-<id>/
//! ├── CACHEDIR.TAG
//! ├── project.json
//! └── task-cache/
//!     ├── v<N>/               results: cache.db, archives/
//!     └── worktrees/v<M>/     worktree records: worktrees.db
//! ```
//!
//! Without one, the store stays in the workspace's
//! `node_modules/.vite/task-cache`. `VITE_CACHE_PATH` names the folder either
//! way.
//!
//! `N` is the cache version and `M` the version of the worktree records (see
//! `super::owned`). `vp cache clean` removes every `v<N>` and keeps
//! `worktrees`: the records say which files in a tree the task runner put
//! there, which stays true without the results. `vp cache clean --all`
//! removes both.

use std::{
    ffi::OsStr,
    io,
    time::{Duration, SystemTime},
};

use sha2::{Digest as _, Sha256};
use vt_path::{AbsolutePath, AbsolutePathBuf};
use vt_str::Str;

use super::git::GitRepository;

/// The folder of a cache directory that holds one directory per project.
const PROJECTS_DIR: &str = "projects";

/// The folder of a project's directory that holds the task cache.
const TASK_CACHE_DIR: &str = "task-cache";

/// The folder of the task cache that holds the worktree records, one folder
/// per version of them.
pub const WORKTREE_RECORDS_DIR: &str = "worktrees";

/// The file of a project's directory that names its repository. Its
/// modification time is when a run last used the project.
const PROJECT_FILE: &str = "project.json";

/// How stale [`PROJECT_FILE`]'s modification time gets before a run updates
/// it.
const PROJECT_TOUCH_INTERVAL: Duration = Duration::from_secs(60 * 60);

/// The longest folder name a project's name takes from its repository.
const MAX_PROJECT_NAME_LEN: usize = 48;

/// Where the store of one workspace is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoreLocation {
    /// The folder of the task cache, which `vp cache dir` prints. It holds
    /// the results, one folder per cache version, and the worktree records
    /// (see [`Self::records_dir`]). `vp cache clean` empties it but for the
    /// records, and `vp cache clean --all` removes it.
    pub root: AbsolutePathBuf,
    /// The project's directory, when the store is in a cache directory.
    pub project: Option<Project>,
    /// The folder in the workspace that earlier versions kept the cache in,
    /// when the store is elsewhere.
    pub legacy: Option<AbsolutePathBuf>,
}

/// One project's directory in a cache directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Project {
    /// `<cache>/projects/<name>-<id>`.
    pub dir: AbsolutePathBuf,
    /// What the directory is named from: the repository's common git
    /// directory, or the workspace root outside a repository.
    pub repository: AbsolutePathBuf,
}

/// The path that names `path` in the store: its canonical form, so that one
/// folder reached through a symlink, a verbatim (`\\?\`) prefix or, on Windows,
/// another letter case names one worktree and one project. A path that
/// can't be resolved names itself.
#[must_use]
pub fn identity_of(path: &AbsolutePath) -> AbsolutePathBuf {
    std::fs::canonicalize(path.as_path())
        .ok()
        .and_then(AbsolutePathBuf::new)
        .unwrap_or_else(|| path.to_absolute_path_buf())
}

impl StoreLocation {
    /// The store of the workspace at `workspace_root`, in `repository` if
    /// it's in one. `cache_path` is the folder `VITE_CACHE_PATH` names, and
    /// `cache_home` the cache directory of the program that embeds the task
    /// runner.
    #[must_use]
    pub fn resolve(
        workspace_root: &AbsolutePath,
        repository: Option<&GitRepository>,
        cache_path: Option<&AbsolutePath>,
        cache_home: Option<&AbsolutePath>,
    ) -> Self {
        let in_workspace = workspace_root.join("node_modules").join(".vite").join(TASK_CACHE_DIR);
        if let Some(root) = cache_path {
            let root = root.to_absolute_path_buf();
            let legacy = (root != in_workspace).then_some(in_workspace);
            return Self { root, project: None, legacy };
        }
        let Some(cache_home) = cache_home else {
            return Self { root: in_workspace, project: None, legacy: None };
        };
        let identity = identity_of(repository.map_or(workspace_root, GitRepository::common_dir));
        let dir = cache_home.join(PROJECTS_DIR).join(project_dir_name(&identity).as_str());
        Self {
            root: dir.join(TASK_CACHE_DIR),
            project: Some(Project { dir, repository: identity }),
            legacy: Some(in_workspace),
        }
    }

    /// The folder of the results for the cache version `version_dir`, such
    /// as `v31`.
    #[must_use]
    pub fn store_dir(&self, version_dir: &str) -> AbsolutePathBuf {
        self.root.join(version_dir)
    }

    /// The folder of the worktree records for the records version
    /// `version_dir`, such as `v1`.
    #[must_use]
    pub fn records_dir(&self, version_dir: &str) -> AbsolutePathBuf {
        self.root.join(WORKTREE_RECORDS_DIR).join(version_dir)
    }

    /// Remove the task cache, as `vp cache clean` does: every entry of
    /// [`Self::root`] except the worktree records, and the folder that
    /// earlier versions kept in the workspace. With `all`, the records go
    /// too, and the folder with them.
    ///
    /// A folder that a running task runner holds open can't be removed on
    /// Windows, so each entry is tried.
    ///
    /// # Errors
    ///
    /// Returns the first failure, once every entry was tried.
    pub fn clean(&self, all: bool) -> io::Result<()> {
        let remove_whole = |folder: &AbsolutePath| {
            if folder.as_path().exists() {
                std::fs::remove_dir_all(folder.as_path())
            } else {
                Ok(())
            }
        };
        let mut removed = Vec::new();
        // A root that can't be listed holds no records to keep.
        match std::fs::read_dir(self.root.as_path()) {
            Ok(entries) if !all => {
                for entry in entries.flatten() {
                    if entry.file_name() == WORKTREE_RECORDS_DIR {
                        continue;
                    }
                    let is_dir = entry.file_type().is_ok_and(|kind| kind.is_dir());
                    removed.push(if is_dir {
                        std::fs::remove_dir_all(entry.path())
                    } else {
                        std::fs::remove_file(entry.path())
                    });
                }
            }
            _ => removed.push(remove_whole(&self.root)),
        }
        if let Some(legacy) = &self.legacy {
            removed.push(remove_whole(legacy));
        }
        removed.into_iter().collect()
    }
}

impl Project {
    /// Mark the project's directory as a cache and as in use: write the
    /// files that backup tools and the idle limit read. Failures are left
    /// to the store, which reports a folder it can't write.
    pub fn mark_used(&self) {
        if std::fs::create_dir_all(self.dir.as_path()).is_err() {
            return;
        }
        let tag = self.dir.join("CACHEDIR.TAG");
        if !tag.as_path().exists() {
            let _ = std::fs::write(
                tag.as_path(),
                "Signature: 8a477f597d28d172789f06886806bc55\n\
                 # This file is a cache directory tag created by vp.\n\
                 # For information about cache directory tags see https://bford.info/cachedir/\n",
            );
            exclude_from_backups(&self.dir);
        }
        let file = self.dir.join(PROJECT_FILE);
        let last_used = std::fs::metadata(file.as_path()).and_then(|metadata| metadata.modified());
        if let Ok(last_used) = last_used {
            let stale = SystemTime::now()
                .duration_since(last_used)
                .is_ok_and(|age| age > PROJECT_TOUCH_INTERVAL);
            if stale && let Ok(file) = std::fs::OpenOptions::new().write(true).open(file.as_path())
            {
                let _ = file.set_modified(SystemTime::now());
            }
        } else {
            let content = serde_json::json!({
                "repository": self.repository.as_path().to_string_lossy(),
            });
            let _ = std::fs::write(file.as_path(), content.to_string());
        }
    }

    /// Remove the other projects of this project's cache directory that no
    /// run used for `idle`: a deleted or moved repository leaves a directory
    /// that its own runs will never trim. A directory without
    /// [`PROJECT_FILE`] isn't a project and stays.
    pub fn remove_idle_siblings(&self, idle: Duration) {
        let Some(projects) = self.dir.parent() else {
            return;
        };
        let Ok(entries) = std::fs::read_dir(projects.as_path()) else {
            return;
        };
        let now = SystemTime::now();
        for entry in entries.flatten() {
            let path = entry.path();
            if path == self.dir.as_path() {
                continue;
            }
            let last_used =
                std::fs::metadata(path.join(PROJECT_FILE)).and_then(|metadata| metadata.modified());
            let Ok(last_used) = last_used else {
                continue;
            };
            if now.duration_since(last_used).is_ok_and(|age| age > idle) {
                tracing::debug!(project = %path.display(), "removing an idle project's cache");
                let _ = std::fs::remove_dir_all(&path);
            }
        }
    }
}

/// `<name>-<id>` for the project named from `identity`: the folder name of
/// its repository and a digest of `identity`'s path. Moving the repository
/// gives it another name.
fn project_dir_name(identity: &AbsolutePath) -> Str {
    let folder = if identity.as_path().file_name() == Some(OsStr::new(".git")) {
        identity.parent().unwrap_or(identity)
    } else {
        identity
    };
    let folder_name =
        folder.as_path().file_name().map(|name| name.to_string_lossy()).unwrap_or_default();
    let mut name = Str::default();
    for char in folder_name.chars().take(MAX_PROJECT_NAME_LEN) {
        name.push(if char.is_ascii_alphanumeric() || "._-".contains(char) { char } else { '_' });
    }
    if name.trim_matches('.').is_empty() {
        name = Str::from("project");
    }
    let digest = Sha256::digest(identity.as_path().as_os_str().as_encoded_bytes());
    let mut id = Str::default();
    for byte in &digest[..8] {
        id.push_str(&vt_str::format!("{byte:02x}"));
    }
    vt_str::format!("{name}-{id}")
}

/// Keep Time Machine from copying `dir`, as `tmutil addexclusion` does.
#[cfg(target_os = "macos")]
fn exclude_from_backups(dir: &AbsolutePath) {
    use std::os::unix::ffi::OsStrExt as _;

    /// The binary property list of the string `com.apple.backupd`.
    const VALUE: &[u8] = b"bplist00_\x10\x11com.apple.backupd\x08\0\0\0\0\0\0\x01\x01\0\0\0\0\0\0\0\x01\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\x1c";
    const NAME: &std::ffi::CStr = c"com.apple.metadata:com_apple_backup_excludeItem";

    let Ok(path) = std::ffi::CString::new(dir.as_path().as_os_str().as_bytes()) else {
        return;
    };
    // SAFETY: `path` and `NAME` are NUL-terminated strings, and `VALUE` is
    // valid for the length passed with it. The call keeps none of them.
    let result = unsafe {
        nix::libc::setxattr(path.as_ptr(), NAME.as_ptr(), VALUE.as_ptr().cast(), VALUE.len(), 0, 0)
    };
    if result != 0 {
        tracing::debug!(
            error = %std::io::Error::last_os_error(),
            "failed to exclude the cache from backups"
        );
    }
}

#[cfg(not(target_os = "macos"))]
const fn exclude_from_backups(_dir: &AbsolutePath) {}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root(dir: &tempfile::TempDir) -> AbsolutePathBuf {
        AbsolutePathBuf::new(dir.path().canonicalize().unwrap()).unwrap()
    }

    fn write(root: &AbsolutePath, name: &str, content: &str) {
        let path = root.join(name);
        std::fs::create_dir_all(path.parent().unwrap().as_path()).unwrap();
        std::fs::write(path.as_path(), content).unwrap();
    }

    /// One folder has one identity, however its path is spelled.
    #[test]
    fn a_folder_has_one_identity() {
        let dir = tempfile::tempdir().unwrap();
        let real = temp_root(&dir);
        assert_eq!(identity_of(&real), real);

        #[cfg(unix)]
        {
            let link = real.join("link");
            std::os::unix::fs::symlink(real.as_path(), link.as_path()).unwrap();
            assert_eq!(identity_of(&link), real);
        }
        #[cfg(windows)]
        {
            use cow_utils::CowUtils as _;

            // The folder without the verbatim prefix, in another letter case.
            let verbatim = real.as_path().to_str().unwrap();
            let spelled = verbatim.strip_prefix(r"\\?\").unwrap().cow_to_ascii_uppercase();
            let spelled = AbsolutePathBuf::new(spelled.as_ref().into()).unwrap();
            assert_ne!(spelled, real);
            assert_eq!(identity_of(&spelled), real);
        }

        let missing = real.join("missing");
        assert_eq!(identity_of(&missing), missing);
    }

    /// An embedder that passes no cache directory keeps the store in the
    /// workspace.
    #[test]
    fn without_a_cache_directory_the_store_stays_in_the_workspace() {
        let dir = tempfile::tempdir().unwrap();
        let root = temp_root(&dir);
        let location = StoreLocation::resolve(&root, None, None, None);
        assert_eq!(location.root, root.join("node_modules/.vite/task-cache"));
        assert_eq!(location.project, None);
        assert_eq!(location.legacy, None);
        assert_eq!(location.store_dir("v1"), root.join("node_modules/.vite/task-cache/v1"));
        assert_eq!(
            location.records_dir("v2"),
            root.join("node_modules/.vite/task-cache/worktrees/v2")
        );
    }

    /// `vp cache clean` removes the results of every cache version and the
    /// folder that earlier versions kept in the workspace, and keeps the
    /// worktree records. With `--all` the whole folder goes.
    #[test]
    fn clean_keeps_the_worktree_records_unless_told_to_remove_all() {
        let dir = tempfile::tempdir().unwrap();
        let root = temp_root(&dir);
        let named = root.join("elsewhere");
        let location = StoreLocation::resolve(&root, None, Some(&named), None);
        let legacy = location.legacy.clone().unwrap();
        let fill = || {
            for folder in [
                location.store_dir("v1").join("archives/ab"),
                location.store_dir("v2"),
                location.records_dir("v1"),
                legacy.join("worktrees/v1"),
            ] {
                std::fs::create_dir_all(folder.as_path()).unwrap();
                std::fs::write(folder.join("file").as_path(), b"content").unwrap();
            }
            std::fs::write(named.join("stray").as_path(), b"content").unwrap();
        };
        let entries = |folder: &AbsolutePath| -> Vec<std::ffi::OsString> {
            let entries = std::fs::read_dir(folder.as_path()).unwrap();
            entries.map(|entry| entry.unwrap().file_name()).collect()
        };

        fill();
        location.clean(false).unwrap();
        assert_eq!(entries(&named), ["worktrees"]);
        assert!(location.records_dir("v1").join("file").as_path().exists());
        assert!(!legacy.as_path().exists());
        // Nothing but the records is left, and a second clean finds as much.
        location.clean(false).unwrap();
        assert_eq!(entries(&named), ["worktrees"]);

        fill();
        location.clean(true).unwrap();
        assert!(!named.as_path().exists());
        assert!(!legacy.as_path().exists());
        // A folder that isn't there is clean.
        location.clean(false).unwrap();
        location.clean(true).unwrap();
    }

    #[test]
    fn vite_cache_path_names_the_folder() {
        let dir = tempfile::tempdir().unwrap();
        let root = temp_root(&dir);
        let named = root.join("elsewhere");
        let cache_home = root.join("cache");
        let location = StoreLocation::resolve(&root, None, Some(&named), Some(&cache_home));
        assert_eq!(location.root, named);
        assert_eq!(location.project, None);
        assert_eq!(location.legacy, Some(root.join("node_modules/.vite/task-cache")));

        // Naming the workspace's own folder leaves nothing else to clean.
        let in_workspace = root.join("node_modules/.vite/task-cache");
        let location = StoreLocation::resolve(&root, None, Some(&in_workspace), None);
        assert_eq!(location.legacy, None);
    }

    /// The worktrees of a repository resolve to one project, and its
    /// workspaces share it. A workspace outside a repository gets a project
    /// named from its root.
    #[test]
    fn a_repository_has_one_project() {
        let dir = tempfile::tempdir().unwrap();
        let root = temp_root(&dir);
        write(&root, "my repo/.git/HEAD", "ref: refs/heads/main\n");
        write(&root, "my repo/.git/worktrees/linked/commondir", "../..\n");
        let git_dir = root.join("my repo/.git/worktrees/linked");
        write(&root, "linked/.git", &vt_str::format!("gitdir: {}\n", git_dir.as_path().display()));
        std::fs::create_dir_all(root.join("my repo/apps/web").as_path()).unwrap();
        std::fs::create_dir_all(root.join("plain").as_path()).unwrap();
        let cache_home = root.join("cache");

        let project_of = |workspace: &str| {
            let workspace = root.join(workspace);
            let repository = GitRepository::find(&workspace);
            let location =
                StoreLocation::resolve(&workspace, repository.as_ref(), None, Some(&cache_home));
            assert_eq!(location.legacy, Some(workspace.join("node_modules/.vite/task-cache")));
            let project = location.project.unwrap();
            assert_eq!(location.root, project.dir.join("task-cache"));
            project.dir
        };
        let main = project_of("my repo");
        assert_eq!(project_of("linked"), main);
        assert_eq!(project_of("my repo/apps/web"), main);
        let name = main.as_path().file_name().unwrap().to_str().unwrap();
        assert!(name.starts_with("my_repo-"), "{name}");
        assert_eq!(name.len(), "my_repo-".len() + 16);
        assert_eq!(main.parent().unwrap(), cache_home.join("projects"));

        let plain = project_of("plain");
        assert_ne!(plain, main);
        assert!(plain.as_path().file_name().unwrap().to_str().unwrap().starts_with("plain-"));
    }

    #[test]
    fn a_project_is_marked_as_a_cache_in_use() {
        let dir = tempfile::tempdir().unwrap();
        let root = temp_root(&dir);
        let project = Project { dir: root.join("projects/app-1"), repository: root.join("app") };
        project.mark_used();
        project.mark_used();
        let tag = std::fs::read_to_string(project.dir.join("CACHEDIR.TAG").as_path()).unwrap();
        assert!(tag.starts_with("Signature: 8a477f597d28d172789f06886806bc55\n"));
        let file = std::fs::read_to_string(project.dir.join(PROJECT_FILE).as_path()).unwrap();
        let named: serde_json::Value = serde_json::from_str(&file).unwrap();
        assert_eq!(named["repository"], root.join("app").as_path().to_string_lossy().as_ref());
    }

    /// A run removes the projects that no run used within the idle limit,
    /// and leaves its own, the ones in use, and folders that aren't projects.
    #[test]
    fn idle_projects_are_removed() {
        let dir = tempfile::tempdir().unwrap();
        let root = temp_root(&dir);
        let project_at = |name: &str| Project {
            dir: root.join("projects").join(name),
            repository: root.join(name),
        };
        let (current, used, idle) =
            (project_at("current-1"), project_at("used-2"), project_at("idle-3"));
        for project in [&current, &used, &idle] {
            project.mark_used();
        }
        let other = root.join("projects/not-a-project");
        std::fs::create_dir_all(other.as_path()).unwrap();
        let long_ago = SystemTime::now() - Duration::from_secs(40 * 24 * 60 * 60);
        for project in [&current, &idle] {
            let file = std::fs::OpenOptions::new()
                .write(true)
                .open(project.dir.join(PROJECT_FILE).as_path())
                .unwrap();
            file.set_modified(long_ago).unwrap();
        }

        current.remove_idle_siblings(Duration::from_secs(30 * 24 * 60 * 60));
        assert!(current.dir.as_path().exists());
        assert!(used.dir.as_path().exists());
        assert!(!idle.dir.as_path().exists());
        assert!(other.as_path().exists());

        // A run in the project makes it used again.
        current.mark_used();
        let last_used = std::fs::metadata(current.dir.join(PROJECT_FILE).as_path())
            .and_then(|metadata| metadata.modified())
            .unwrap();
        assert!(last_used > long_ago + Duration::from_secs(24 * 60 * 60));
    }
}
