//! What a run reads of the repository it runs in, from the files git keeps
//! there. Nothing here runs git: a lookup of every task would wait for the
//! process, and a machine without git still has a checkout to read.

use std::io::Read as _;

use vt_path::{AbsolutePath, AbsolutePathBuf};
use vt_str::Str;

/// The largest file read here. `packed-refs` of a repository with many tags
/// is the largest of them.
const MAX_FILE_SIZE: u64 = 16 << 20;

/// The git directories of a checkout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitRepository {
    /// This worktree's git directory, which holds its `HEAD`.
    git_dir: AbsolutePathBuf,
    /// The directory the repository's worktrees share, which holds its refs.
    common_dir: AbsolutePathBuf,
}

impl GitRepository {
    /// The repository that holds `start`: the first folder at or above it
    /// with a `.git` entry. `None` outside a repository.
    #[must_use]
    pub fn find(start: &AbsolutePath) -> Option<Self> {
        let mut folder = Some(start);
        while let Some(current) = folder {
            if let Some(git_dir) = git_dir_of(current) {
                let common_dir = common_dir_of(&git_dir);
                return Some(Self { git_dir, common_dir });
            }
            folder = current.parent();
        }
        None
    }

    /// The directory every worktree of the repository resolves to. A
    /// submodule has its own.
    #[must_use]
    pub fn common_dir(&self) -> &AbsolutePath {
        &self.common_dir
    }

    /// The branch the worktree has checked out. `None` on a detached commit.
    #[must_use]
    pub fn current_branch(&self) -> Option<Str> {
        let head = read_small(&self.git_dir.join("HEAD"))?;
        let branch = head.trim().strip_prefix("ref: refs/heads/")?;
        (!branch.is_empty()).then(|| Str::from(branch))
    }

    /// The repository's default branch: the one `origin/HEAD` names, which a
    /// clone records, or else `main` or `master` when the repository has
    /// one. `None` when neither says.
    #[must_use]
    pub fn default_branch(&self) -> Option<Str> {
        let origin_head = read_small(&self.common_dir.join("refs/remotes/origin/HEAD"));
        if let Some(branch) = origin_head
            .as_deref()
            .and_then(|head| head.trim().strip_prefix("ref: refs/remotes/origin/"))
            .filter(|branch| !branch.is_empty())
        {
            return Some(Str::from(branch));
        }
        let packed = read_small(&self.common_dir.join("packed-refs"));
        ["main", "master"]
            .into_iter()
            .find(|branch| self.has_branch(branch, packed.as_deref()))
            .map(Str::from)
    }

    /// Whether the repository has `branch`, locally or on `origin`, as a
    /// loose ref or in `packed`, the content of `packed-refs`.
    fn has_branch(&self, branch: &str, packed: Option<&str>) -> bool {
        [vt_str::format!("refs/heads/{branch}"), vt_str::format!("refs/remotes/origin/{branch}")]
            .iter()
            .any(|name| {
                self.common_dir.join(name.as_str()).as_path().is_file()
                    || packed.is_some_and(|packed| {
                        packed.lines().any(|line| {
                            line.split_once(' ').is_some_and(|(_, packed)| packed == name.as_str())
                        })
                    })
            })
    }
}

/// The git directory that `folder`'s `.git` entry names: the entry itself
/// when it's a folder, or the path its `gitdir:` line holds when it's a
/// file, as in a linked worktree or a submodule.
fn git_dir_of(folder: &AbsolutePath) -> Option<AbsolutePathBuf> {
    let dot_git = folder.join(".git");
    let metadata = std::fs::metadata(dot_git.as_path()).ok()?;
    if metadata.is_dir() {
        return Some(dot_git);
    }
    let content = read_small(&dot_git)?;
    let git_dir = content.lines().find_map(|line| line.strip_prefix("gitdir:"))?.trim();
    (!git_dir.is_empty()).then(|| folder.join(git_dir).clean())
}

/// The directory `git_dir` shares its refs with: the path in its `commondir`
/// file, which a linked worktree has, or else `git_dir` itself.
fn common_dir_of(git_dir: &AbsolutePath) -> AbsolutePathBuf {
    read_small(&git_dir.join("commondir"))
        .map(|content| Str::from(content.trim()))
        .filter(|common_dir| !common_dir.is_empty())
        .map_or_else(
            || git_dir.to_absolute_path_buf(),
            |common_dir| git_dir.join(common_dir.as_str()).clean(),
        )
}

/// The content of the file at `path`, if it's text of at most
/// [`MAX_FILE_SIZE`] bytes.
fn read_small(path: &AbsolutePath) -> Option<Box<str>> {
    let file = std::fs::File::open(path.as_path()).ok()?;
    let mut content = Vec::new();
    file.take(MAX_FILE_SIZE + 1).read_to_end(&mut content).ok()?;
    if u64::try_from(content.len()).ok()? > MAX_FILE_SIZE {
        return None;
    }
    Some(str::from_utf8(&content).ok()?.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(root: &AbsolutePath, name: &str, content: &str) {
        let path = root.join(name);
        std::fs::create_dir_all(path.parent().unwrap().as_path()).unwrap();
        std::fs::write(path.as_path(), content).unwrap();
    }

    fn temp_root(dir: &tempfile::TempDir) -> AbsolutePathBuf {
        AbsolutePathBuf::new(dir.path().canonicalize().unwrap()).unwrap()
    }

    #[test]
    fn a_folder_outside_a_repository_has_none() {
        let dir = tempfile::tempdir().unwrap();
        let root = temp_root(&dir);
        // The temp dir may sit in a repository on a developer's machine, so
        // only a result inside it would be wrong.
        if let Some(repository) = GitRepository::find(&root) {
            assert!(repository.common_dir().strip_prefix(&root).ok().flatten().is_none());
        }
    }

    #[test]
    fn a_checkout_names_its_branches() {
        let dir = tempfile::tempdir().unwrap();
        let root = temp_root(&dir);
        write(&root, ".git/HEAD", "ref: refs/heads/feat/login\n");
        write(&root, ".git/refs/remotes/origin/HEAD", "ref: refs/remotes/origin/trunk\n");
        std::fs::create_dir_all(root.join("packages/app").as_path()).unwrap();

        let repository = GitRepository::find(&root.join("packages/app")).unwrap();
        assert_eq!(repository.common_dir(), root.join(".git"));
        assert_eq!(repository.current_branch().as_deref(), Some("feat/login"));
        assert_eq!(repository.default_branch().as_deref(), Some("trunk"));
    }

    #[test]
    fn a_detached_checkout_has_no_branch() {
        let dir = tempfile::tempdir().unwrap();
        let root = temp_root(&dir);
        write(&root, ".git/HEAD", "5aeb9d01c0ffee5aeb9d01c0ffee5aeb9d01c0ff\n");
        let repository = GitRepository::find(&root).unwrap();
        assert_eq!(repository.current_branch(), None);
        assert_eq!(repository.default_branch(), None);
    }

    /// Without `origin/HEAD`, which `git init` and `git remote add` don't
    /// write, the default branch is `main` or `master` if the repository has
    /// one, loose or packed.
    #[test]
    fn the_default_branch_falls_back_to_main_or_master() {
        let dir = tempfile::tempdir().unwrap();
        let root = temp_root(&dir);
        write(&root, ".git/HEAD", "ref: refs/heads/feat\n");
        write(&root, ".git/refs/heads/master", "5aeb9d01\n");
        let repository = GitRepository::find(&root).unwrap();
        assert_eq!(repository.default_branch().as_deref(), Some("master"));

        write(
            &root,
            ".git/packed-refs",
            "# pack-refs with: peeled fully-peeled sorted\n5aeb9d01 refs/remotes/origin/main\n",
        );
        assert_eq!(repository.default_branch().as_deref(), Some("main"));
    }

    /// A linked worktree's `.git` is a file. Its git directory holds its own
    /// `HEAD` and points at the directory it shares with the main checkout.
    #[test]
    fn a_linked_worktree_shares_the_common_directory() {
        let dir = tempfile::tempdir().unwrap();
        let root = temp_root(&dir);
        write(&root, "main/.git/HEAD", "ref: refs/heads/main\n");
        write(&root, "main/.git/refs/remotes/origin/HEAD", "ref: refs/remotes/origin/main\n");
        write(&root, "main/.git/worktrees/linked/HEAD", "ref: refs/heads/feat\n");
        write(&root, "main/.git/worktrees/linked/commondir", "../..\n");
        let git_dir = root.join("main/.git/worktrees/linked");
        write(&root, "linked/.git", &vt_str::format!("gitdir: {}\n", git_dir.as_path().display()));

        let main = GitRepository::find(&root.join("main")).unwrap();
        let linked = GitRepository::find(&root.join("linked")).unwrap();
        assert_eq!(linked.common_dir(), main.common_dir());
        assert_eq!(linked.current_branch().as_deref(), Some("feat"));
        assert_eq!(main.current_branch().as_deref(), Some("main"));
        assert_eq!(linked.default_branch().as_deref(), Some("main"));
    }

    /// A submodule's `.git` file names a git directory inside its parent's,
    /// relative to the submodule. It has no `commondir`, so it's a repository
    /// of its own.
    #[test]
    fn a_submodule_is_its_own_repository() {
        let dir = tempfile::tempdir().unwrap();
        let root = temp_root(&dir);
        write(&root, ".git/HEAD", "ref: refs/heads/main\n");
        write(&root, ".git/modules/lib/HEAD", "ref: refs/heads/stable\n");
        write(&root, "vendor/lib/.git", "gitdir: ../../.git/modules/lib\n");

        let submodule = GitRepository::find(&root.join("vendor/lib")).unwrap();
        assert_eq!(submodule.common_dir(), root.join(".git/modules/lib"));
        assert_eq!(submodule.current_branch().as_deref(), Some("stable"));
    }
}
