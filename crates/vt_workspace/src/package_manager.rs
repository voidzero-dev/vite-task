use std::{
    fs,
    sync::{Arc, OnceLock},
};

use vt_path::{AbsolutePath, RelativePathBuf};

use crate::{Error, PnpmWorkspace, WorkspaceMemberGlobs};

/// The contents of a file bundled with its absolute path for error context.
///
/// The file is read to memory on construction and its handle closed
/// immediately — the struct itself never holds a live OS file handle. This
/// keeps long-lived `WorkspaceRoot`s (held across an entire `vp run` session)
/// from pinning files like `pnpm-workspace.yaml`, which on Windows could
/// otherwise block pnpm's atomic write-and-rename and fail with EPERM
/// (<https://github.com/voidzero-dev/vite-plus/issues/1357>).
#[derive(Debug)]
pub struct FileWithPath {
    content: Vec<u8>,
    path: Arc<AbsolutePath>,
}

impl FileWithPath {
    /// Open a file at the given path and read its contents into memory.
    ///
    /// # Errors
    /// Returns an error if the file cannot be read.
    pub fn open(path: Arc<AbsolutePath>) -> Result<Self, Error> {
        let content = fs::read(&*path)?;
        Ok(Self { content, path })
    }

    /// Try to read a file, returning None if it doesn't exist.
    ///
    /// # Errors
    /// Returns an error if the file exists but cannot be read.
    pub fn open_if_exists(path: Arc<AbsolutePath>) -> Result<Option<Self>, Error> {
        match fs::read(&*path) {
            Ok(content) => Ok(Some(Self { content, path })),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    /// Get the file contents as a byte slice.
    #[must_use]
    pub fn content(&self) -> &[u8] {
        &self.content
    }

    /// Get the file path.
    #[must_use]
    pub const fn path(&self) -> &Arc<AbsolutePath> {
        &self.path
    }
}

/// The contents of a `pnpm-workspace.yaml` file and its parsed settings.
///
/// The YAML is parsed on first use, and the result stays with these file
/// contents. Workspace member lookup, package graph loading, and settings such
/// as [`pm_on_fail`](Self::pm_on_fail) share one parse. Each
/// [`find_workspace_root`] call reads the file again, so it sees later edits.
#[derive(Debug)]
pub struct PnpmWorkspaceFile {
    file: FileWithPath,
    parsed: OnceLock<PnpmWorkspace>,
}

impl From<FileWithPath> for PnpmWorkspaceFile {
    fn from(file: FileWithPath) -> Self {
        Self { file, parsed: OnceLock::new() }
    }
}

impl PnpmWorkspaceFile {
    /// Get the file contents as a byte slice.
    #[must_use]
    pub fn content(&self) -> &[u8] {
        self.file.content()
    }

    /// Get the file path.
    #[must_use]
    pub const fn path(&self) -> &Arc<AbsolutePath> {
        self.file.path()
    }

    /// Get the raw `pmOnFail` setting, without validation of the value.
    ///
    /// Returns `None` if the setting is missing or is not a string.
    ///
    /// # Errors
    /// Returns an error if the file is not valid `pnpm-workspace.yaml`.
    pub fn pm_on_fail(&self) -> Result<Option<&str>, Error> {
        Ok(self.parsed()?.pm_on_fail.as_deref())
    }

    /// Parse the file on first use. A failed parse is not kept, so each call
    /// after a failure returns a new error.
    pub(crate) fn parsed(&self) -> Result<&PnpmWorkspace, Error> {
        if let Some(parsed) = self.parsed.get() {
            return Ok(parsed);
        }
        let parsed = PnpmWorkspace::parse(&self.file)?;
        Ok(self.parsed.get_or_init(|| parsed))
    }
}

/// The package root directory and its package.json file.
#[derive(Debug)]
pub struct PackageRoot<'a> {
    pub path: &'a AbsolutePath,
    pub cwd: RelativePathBuf,
    pub package_json: FileWithPath,
}

/// Find the package root directory from the current working directory. `original_cwd` must be absolute.
///
/// If the package.json file is not found, will return `PackageJsonNotFound` error.
///
/// # Errors
/// Returns an error if no `package.json` is found in any ancestor directory, or if a path cannot be stripped.
///
/// # Panics
/// Panics if `original_cwd` is not within the found package root (should not happen in practice).
pub fn find_package_root(original_cwd: &AbsolutePath) -> Result<PackageRoot<'_>, Error> {
    let mut cwd = original_cwd;
    loop {
        // Check for package.json
        let package_json_path: Arc<AbsolutePath> = cwd.join("package.json").into();
        if let Some(file_with_path) = FileWithPath::open_if_exists(package_json_path)? {
            return Ok(PackageRoot {
                path: cwd,
                cwd: original_cwd.strip_prefix(cwd)?.expect("cwd must be within the package root"),
                package_json: file_with_path,
            });
        }

        if let Some(parent) = cwd.parent() {
            // Move up one directory
            cwd = parent;
        } else {
            // We've reached the root, return PackageJsonNotFound error.
            return Err(Error::PackageJsonNotFound(original_cwd.to_absolute_path_buf()));
        }
    }
}

/// The workspace file.
///
/// - `PnpmWorkspaceYaml` is the pnpm workspace file.
/// - `NpmWorkspaceJson` is the package.json file of a yarn/npm workspace.
/// - `NonWorkspacePackage` is the package.json file of a non-workspace package.
#[derive(Debug)]
pub enum WorkspaceFile {
    /// The pnpm-workspace.yaml file of a pnpm workspace.
    PnpmWorkspaceYaml(PnpmWorkspaceFile),
    /// The package.json file of a yarn/npm workspace.
    NpmWorkspaceJson(FileWithPath),
    /// The package.json file of a non-workspace package.
    NonWorkspacePackage(FileWithPath),
}

/// The workspace root directory and its workspace file.
///
/// If the workspace file is not found, but a package is found, `workspace_file` will be `NonWorkspacePackage` with the `package.json` File.
#[derive(Debug)]
pub struct WorkspaceRoot {
    /// The absolute path of the workspace root directory.
    pub path: Arc<AbsolutePath>,
    /// The workspace file.
    pub workspace_file: WorkspaceFile,
}

/// Find the workspace root directory from the current working directory. `original_cwd` must be absolute.
///
/// Returns the workspace root and the relative path from the workspace root to the original cwd.
///
/// Like npm, a workspace is only used if its member globs include the package nearest to `original_cwd`, so a package
/// nested in a workspace directory without being declared as a member is not treated as part of that workspace.
///
/// If the workspace file is not found, but a package is found, `workspace_file` will be `NonWorkspacePackage` with the `package.json` File.
///
/// If neither workspace nor package is found, will return `PackageJsonNotFound` error.
///
/// # Errors
/// Returns an error if no workspace or package is found, or if file I/O or JSON/YAML parsing fails.
///
/// # Panics
/// Panics if `original_cwd` is not within the found workspace root (should not happen in practice).
pub fn find_workspace_root(
    original_cwd: &AbsolutePath,
) -> Result<(WorkspaceRoot, RelativePathBuf), Error> {
    let mut cwd = original_cwd;
    let mut nearest_package: Option<&AbsolutePath> = None;

    loop {
        // Check for pnpm-workspace.yaml for pnpm workspace
        let pnpm_workspace_path: Arc<AbsolutePath> = cwd.join("pnpm-workspace.yaml").into();
        let pnpm_workspace =
            FileWithPath::open_if_exists(pnpm_workspace_path)?.map(PnpmWorkspaceFile::from);
        let is_pnpm_workspace = pnpm_workspace.is_some();
        if let Some(file) = pnpm_workspace
            && includes_package(cwd, nearest_package, || {
                WorkspaceMemberGlobs::from_pnpm_workspace_yaml(&file)
            })?
        {
            let relative_cwd =
                original_cwd.strip_prefix(cwd)?.expect("cwd must be within the pnpm workspace");
            return Ok((
                WorkspaceRoot {
                    path: Arc::from(cwd),
                    // Keeps the parse result from member lookup for later reads.
                    workspace_file: WorkspaceFile::PnpmWorkspaceYaml(file),
                },
                relative_cwd,
            ));
        }

        // Check for package.json with workspaces field for npm/yarn workspace
        let package_json_path: Arc<AbsolutePath> = cwd.join("package.json").into();
        if let Some(file_with_path) = FileWithPath::open_if_exists(package_json_path)? {
            let package_json: serde_json::Value = serde_json::from_slice(crate::strip_bom(
                file_with_path.content(),
            ))
            .map_err(|e| Error::SerdeJson {
                file_path: Arc::clone(file_with_path.path()),
                serde_json_error: e,
            })?;
            // pnpm defines membership even when its globs exclude the current package.
            if !is_pnpm_workspace
                && package_json.get("workspaces").is_some()
                && includes_package(cwd, nearest_package, || {
                    WorkspaceMemberGlobs::from_npm_workspace_json(&file_with_path)
                })?
            {
                let relative_cwd =
                    original_cwd.strip_prefix(cwd)?.expect("cwd must be within the workspace");
                return Ok((
                    WorkspaceRoot {
                        path: Arc::from(cwd),
                        workspace_file: WorkspaceFile::NpmWorkspaceJson(file_with_path),
                    },
                    relative_cwd,
                ));
            }
            nearest_package.get_or_insert(cwd);
        }

        // TODO(@fengmk2): other package manager support

        // Move up one directory
        if let Some(parent) = cwd.parent() {
            cwd = parent;
        } else {
            // We've reached the root, try to find the package root and return the non-workspace package.
            let package_root = find_package_root(original_cwd)?;
            let workspace_file = WorkspaceFile::NonWorkspacePackage(package_root.package_json);
            return Ok((
                WorkspaceRoot { path: Arc::from(package_root.path), workspace_file },
                package_root.cwd,
            ));
        }
    }
}

/// Checks whether the workspace at `workspace_root` includes the nearest package found below it.
///
/// Without a package below it, `original_cwd` belongs to the workspace root package itself.
fn includes_package<'a>(
    workspace_root: &AbsolutePath,
    nearest_package: Option<&AbsolutePath>,
    member_globs: impl FnOnce() -> Result<WorkspaceMemberGlobs<'a>, Error>,
) -> Result<bool, Error> {
    let Some(nearest_package) = nearest_package else {
        return Ok(true);
    };
    // SAFETY: `nearest_package` is found while walking up from `original_cwd` to `workspace_root`.
    let package_path = nearest_package
        .strip_prefix(workspace_root)?
        .expect("nearest package must be within the workspace root");
    member_globs()?.includes(&package_path)
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;

    /// Regression test for <https://github.com/voidzero-dev/vite-plus/issues/1357>:
    /// on Windows, an open handle to `pnpm-workspace.yaml` without
    /// `FILE_SHARE_DELETE` blocks pnpm's atomic write-tmp-then-rename.
    #[test]
    fn find_workspace_root_does_not_lock_pnpm_workspace_yaml() {
        let temp_dir = TempDir::new().unwrap();
        let temp_dir_path = AbsolutePath::new(temp_dir.path()).unwrap();
        let ws_yaml = temp_dir_path.join("pnpm-workspace.yaml");
        let ws_yaml_tmp = temp_dir_path.join("pnpm-workspace.yaml.tmp");

        fs::write(&ws_yaml, b"packages:\n  - apps/*\n").unwrap();

        let (workspace_root, _) = find_workspace_root(temp_dir_path).unwrap();

        fs::write(&ws_yaml_tmp, b"packages:\n  - apps/*\n  - packages/*\n").unwrap();
        fs::rename(&ws_yaml_tmp, &ws_yaml)
            .expect("rename over pnpm-workspace.yaml must succeed while WorkspaceRoot is alive");

        drop(workspace_root);
    }

    /// Linux-only: `/proc/self/fd` lets us verify no descriptor remains
    /// pointing at `pnpm-workspace.yaml` regardless of Rust's default
    /// share mode on the platform.
    #[cfg(target_os = "linux")]
    #[test]
    fn find_workspace_root_releases_pnpm_workspace_yaml_fd_on_linux() {
        let temp_dir = TempDir::new().unwrap();
        let temp_dir_path = AbsolutePath::new(temp_dir.path()).unwrap();
        let ws_yaml = temp_dir_path.join("pnpm-workspace.yaml");
        fs::write(&ws_yaml, b"packages:\n  - apps/*\n").unwrap();

        let (workspace_root, _) = find_workspace_root(temp_dir_path).unwrap();

        let ws_yaml_canonical = fs::canonicalize(&ws_yaml).unwrap();
        let mut open_to_target = 0;
        for entry in fs::read_dir("/proc/self/fd").unwrap().flatten() {
            if let Ok(link) = fs::read_link(entry.path())
                && link == ws_yaml_canonical
            {
                open_to_target += 1;
            }
        }
        assert_eq!(
            open_to_target, 0,
            "expected no open file descriptor for pnpm-workspace.yaml, got {open_to_target}",
        );
        drop(workspace_root);
    }

    #[test]
    fn file_with_path_content_matches_file_on_disk() {
        let temp_dir = TempDir::new().unwrap();
        let temp_dir_path = AbsolutePath::new(temp_dir.path()).unwrap();
        let path: Arc<AbsolutePath> = temp_dir_path.join("pnpm-workspace.yaml").into();
        fs::write(&*path, b"packages:\n  - apps/*\n").unwrap();

        let file_with_path = FileWithPath::open(Arc::clone(&path)).unwrap();
        assert_eq!(file_with_path.content(), b"packages:\n  - apps/*\n");
        assert_eq!(&**file_with_path.path(), &*path);
    }

    #[test]
    fn file_with_path_open_if_exists_returns_none_when_missing() {
        let temp_dir = TempDir::new().unwrap();
        let temp_dir_path = AbsolutePath::new(temp_dir.path()).unwrap();
        let path: Arc<AbsolutePath> = temp_dir_path.join("missing.yaml").into();
        assert!(FileWithPath::open_if_exists(path).unwrap().is_none());
    }

    fn pnpm_workspace_parse_count() -> usize {
        crate::PNPM_WORKSPACE_PARSE_COUNT.with(std::cell::Cell::get)
    }

    fn pnpm_workspace_file(root: &WorkspaceRoot) -> &PnpmWorkspaceFile {
        let WorkspaceFile::PnpmWorkspaceYaml(file) = &root.workspace_file else {
            panic!("expected a pnpm workspace, got {:?}", root.workspace_file);
        };
        file
    }

    /// Creates a pnpm workspace with the members `packages/a` and `packages/excluded`.
    fn create_pnpm_workspace(yaml: &[u8]) -> TempDir {
        let temp_dir = TempDir::new().unwrap();
        let root = AbsolutePath::new(temp_dir.path()).unwrap();
        fs::write(root.join("pnpm-workspace.yaml"), yaml).unwrap();
        fs::write(root.join("package.json"), r#"{"name":"root"}"#).unwrap();
        for name in ["a", "excluded"] {
            let dir = root.join("packages").join(name);
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("package.json"), vt_str::format!(r#"{{"name":"{name}"}}"#).as_str())
                .unwrap();
        }
        temp_dir
    }

    #[test]
    fn root_lookup_parses_pnpm_workspace_yaml_on_first_read() {
        let temp_dir = create_pnpm_workspace(b"packages:\n  - packages/*\npmOnFail: error\n");
        let root_path = AbsolutePath::new(temp_dir.path()).unwrap();

        let before = pnpm_workspace_parse_count();
        let (root, cwd) = find_workspace_root(root_path).unwrap();
        assert_eq!(cwd.as_str(), "");
        assert_eq!(pnpm_workspace_parse_count() - before, 0);

        let file = pnpm_workspace_file(&root);
        assert_eq!(file.pm_on_fail().unwrap(), Some("error"));
        assert_eq!(crate::load_package_graph(&root).unwrap().node_count(), 3);
        assert_eq!(pnpm_workspace_parse_count() - before, 1);
    }

    #[test]
    fn root_lookup_reports_invalid_pnpm_workspace_yaml_on_first_read() {
        let temp_dir = create_pnpm_workspace(b"packages: [\n");
        let root_path = AbsolutePath::new(temp_dir.path()).unwrap();

        let (root, _) = find_workspace_root(root_path).unwrap();
        let file = pnpm_workspace_file(&root);
        for error in [file.pm_on_fail().unwrap_err(), crate::load_package_graph(&root).unwrap_err()]
        {
            let Error::SerdeYaml { file_path, .. } = error else {
                panic!("expected a YAML error, got {error:?}");
            };
            assert_eq!(&*file_path, &*root_path.join("pnpm-workspace.yaml"));
        }
    }

    #[test]
    fn member_lookup_shares_one_parse_with_settings_and_package_graph() {
        let temp_dir = create_pnpm_workspace(b"packages:\n  - packages/*\npmOnFail: error\n");
        let member = AbsolutePath::new(temp_dir.path()).unwrap().join("packages/a");

        let before = pnpm_workspace_parse_count();
        let (root, cwd) = find_workspace_root(&member).unwrap();
        assert_eq!(cwd.as_str(), "packages/a");
        assert_eq!(pnpm_workspace_parse_count() - before, 1);

        let file = pnpm_workspace_file(&root);
        let first = file.pm_on_fail().unwrap().unwrap();
        assert_eq!(first, "error");
        assert_eq!(crate::load_package_graph(&root).unwrap().node_count(), 3);
        let second = file.pm_on_fail().unwrap().unwrap();
        assert!(std::ptr::eq(first, second), "both reads must use the same parse result");
        assert_eq!(pnpm_workspace_parse_count() - before, 1);
    }

    #[test]
    fn pm_on_fail_returns_raw_strings_and_ignores_other_values() {
        for (setting, expected) in [
            ("", None),
            ("pmOnFail:", None),
            ("pmOnFail: warn", Some("warn")),
            ("pmOnFail: not-a-policy", Some("not-a-policy")),
            ("pmOnFail: 1", None),
            ("pmOnFail: true", None),
            ("pmOnFail: [error]", None),
            ("pmOnFail: { policy: error }", None),
            ("pmOnFail: !custom error", None),
        ] {
            let yaml = vt_str::format!("packages:\n  - packages/*\n{setting}\n");
            let temp_dir = create_pnpm_workspace(yaml.as_bytes());
            let member = AbsolutePath::new(temp_dir.path()).unwrap().join("packages/a");

            let (root, cwd) = find_workspace_root(&member).unwrap();
            assert_eq!(cwd.as_str(), "packages/a", "{setting}");
            assert_eq!(pnpm_workspace_file(&root).pm_on_fail().unwrap(), expected, "{setting}");
        }
    }

    #[test]
    fn member_lookup_reads_pnpm_workspace_yaml_with_bom() {
        let temp_dir =
            create_pnpm_workspace(b"\xEF\xBB\xBFpackages:\n  - packages/*\npmOnFail: warn\n");
        let member = AbsolutePath::new(temp_dir.path()).unwrap().join("packages/a");

        let (root, cwd) = find_workspace_root(&member).unwrap();
        assert_eq!(cwd.as_str(), "packages/a");
        assert_eq!(pnpm_workspace_file(&root).pm_on_fail().unwrap(), Some("warn"));
    }

    #[test]
    fn excluded_member_does_not_use_pnpm_workspace() {
        let temp_dir = create_pnpm_workspace(
            b"packages:\n  - packages/*\n  - '!packages/excluded'\npmOnFail: error\n",
        );
        let root_path = AbsolutePath::new(temp_dir.path()).unwrap();

        let excluded = root_path.join("packages/excluded");
        let (root, cwd) = find_workspace_root(&excluded).unwrap();
        assert!(matches!(root.workspace_file, WorkspaceFile::NonWorkspacePackage(_)));
        assert_eq!(&*root.path, &*excluded);
        assert_eq!(cwd.as_str(), "");

        let (root, _) = find_workspace_root(&root_path.join("packages/a")).unwrap();
        assert_eq!(pnpm_workspace_file(&root).pm_on_fail().unwrap(), Some("error"));
        let graph = crate::load_package_graph(&root).unwrap();
        let names = graph.node_weights().map(|node| node.package_json.name.as_str());
        assert_eq!(names.collect::<Vec<_>>(), ["a", "root"]);
    }

    #[test]
    fn new_lookup_reads_updated_pnpm_workspace_yaml() {
        let temp_dir = create_pnpm_workspace(b"packages:\n  - packages/*\npmOnFail: error\n");
        let root_path = AbsolutePath::new(temp_dir.path()).unwrap();

        let (old_root, _) = find_workspace_root(root_path).unwrap();
        assert_eq!(pnpm_workspace_file(&old_root).pm_on_fail().unwrap(), Some("error"));

        fs::write(
            root_path.join("pnpm-workspace.yaml"),
            b"packages:\n  - packages/*\npmOnFail: ignore\n",
        )
        .unwrap();
        let (new_root, _) = find_workspace_root(root_path).unwrap();
        assert_eq!(pnpm_workspace_file(&new_root).pm_on_fail().unwrap(), Some("ignore"));
        assert_eq!(pnpm_workspace_file(&old_root).pm_on_fail().unwrap(), Some("error"));
    }
}
