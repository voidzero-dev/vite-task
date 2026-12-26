mod error;
pub mod package;
pub mod package_filter;
pub mod package_graph;
mod package_manager;

use std::{collections::hash_map::Entry, fs, io, sync::Arc};

use petgraph::graph::{DefaultIx, DiGraph, EdgeIndex, IndexType, NodeIndex};
use rustc_hash::{FxHashMap as HashMap, FxHashSet as HashSet};
use serde::Deserialize;
use serde_norway::Value as YamlValue;
use vec1::smallvec_v1::SmallVec1;
use vt_glob::path::PathGlobSet;
use vt_path::{AbsolutePath, AbsolutePathBuf, RelativePath, RelativePathBuf};
use vt_str::Str;
use wax::{
    Glob,
    walk::{Entry as _, FileIterator as _},
};

use crate::package::version_satisfies;
pub use crate::{
    error::Error,
    package::{DependencyType, PackageJson},
    package_manager::{
        FileWithPath, WorkspaceFile, WorkspaceRoot, find_package_root, find_workspace_root,
    },
};

/// Strip a leading UTF-8 byte order mark (BOM) from `bytes`, if present.
///
/// Some editors and tools (notably on Windows, e.g. Notepad or PowerShell's
/// `>` redirection) write `package.json` with a UTF-8 BOM (`EF BB BF`).
/// `serde_json` does not accept a leading BOM and fails with a parse error, so
/// we trim it before parsing.
pub(crate) fn strip_bom(bytes: &[u8]) -> &[u8] {
    bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes)
}

/// The workspace configuration for pnpm.
#[derive(Debug, Deserialize)]
struct PnpmWorkspace {
    /// The packages to include in the workspace.
    ///
    /// <https://pnpm.io/pnpm-workspace_yaml>
    #[serde(default)]
    packages: Vec<Str>,
}

/// The default catalog name used when `catalog:` has no explicit name.
const DEFAULT_CATALOG_NAME: &str = "default";

/// Raw catalog fields from `pnpm-workspace.yaml`.
#[derive(Default, Deserialize)]
struct PnpmCatalogs {
    #[serde(default)]
    catalog: YamlValue,
    #[serde(default)]
    catalogs: YamlValue,
}

/// Normalized workspace dependency catalogs, keyed by catalog name
/// (`"default"` for the default catalog) and then by package name.
#[derive(Debug, Default)]
pub(crate) struct WorkspaceCatalogs {
    catalogs: HashMap<Str, HashMap<Str, Str>>,
}

impl WorkspaceCatalogs {
    fn from_pnpm_workspace_yaml(file_with_path: &FileWithPath) -> Self {
        // pnpm accepts repeated `<<` keys, which serde_norway rejects in catalog mappings.
        let raw: PnpmCatalogs = match serde_norway::from_slice(strip_bom(file_with_path.content()))
        {
            Ok(raw) => raw,
            Err(err) => {
                tracing::debug!(
                    path = %file_with_path.path().as_path().display(),
                    %err,
                    "Ignoring unreadable pnpm catalogs",
                );
                return Self::default();
            }
        };

        let mut catalogs = HashMap::default();
        if let Some(default_catalog) = parse_yaml_catalog(raw.catalog) {
            catalogs.insert(Str::from(DEFAULT_CATALOG_NAME), default_catalog);
        }
        let mut raw_catalogs = raw.catalogs;
        let _ = raw_catalogs.apply_merge();
        if let YamlValue::Mapping(named_catalogs) = raw_catalogs {
            for (name, entries) in named_catalogs {
                if let YamlValue::String(name) = name
                    && let Some(catalog) = parse_yaml_catalog(entries)
                {
                    catalogs.insert(Str::from(name), catalog);
                }
            }
        }
        Self { catalogs }
    }

    pub(crate) fn resolve(&self, package: &str, specifier: &str) -> Option<&str> {
        let name = specifier.strip_prefix("catalog:")?.trim();
        let name = if name.is_empty() { DEFAULT_CATALOG_NAME } else { name };
        self.catalogs.get(name)?.get(package).map(Str::as_str)
    }
}

fn parse_yaml_catalog(mut value: YamlValue) -> Option<HashMap<Str, Str>> {
    let _ = value.apply_merge();
    let YamlValue::Mapping(mapping) = value else {
        return None;
    };
    Some(
        mapping
            .into_iter()
            .filter_map(|(k, v)| match (k, v) {
                (YamlValue::String(k), YamlValue::String(v)) => Some((Str::from(k), Str::from(v))),
                _ => None,
            })
            .collect(),
    )
}

/// The `workspaces` field in package.json can be either an array of glob patterns
/// or an object with a `packages` field (used by Bun catalogs and Yarn classic nohoist).
///
/// Array form: `"workspaces": ["packages/*", "apps/*"]`
/// Object form: `"workspaces": {"packages": ["packages/*", "apps/*"], "catalog": {...}}`
///
/// Bun: <https://bun.sh/docs/pm/workspaces>
/// Yarn classic: <https://classic.yarnpkg.com/en/docs/workspaces/>
#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum NpmWorkspaces {
    /// Array of glob patterns (npm, yarn, bun).
    Array(Vec<Str>),
    /// Object form with a `packages` field (Bun catalogs, Yarn classic nohoist).
    Object { packages: Vec<Str> },
}

impl NpmWorkspaces {
    fn into_packages(self) -> Vec<Str> {
        match self {
            Self::Array(packages) | Self::Object { packages } => packages,
        }
    }
}

/// The workspace configuration for npm/yarn/bun.
///
/// npm: <https://docs.npmjs.com/cli/v11/using-npm/workspaces>
/// yarn: <https://yarnpkg.com/features/workspaces>
/// bun: <https://bun.sh/docs/pm/workspaces>
#[derive(Debug, Deserialize)]
struct NpmWorkspace {
    /// Glob patterns referencing the workspaces of the project.
    /// Accepts both array form and object form (with `packages` key).
    workspaces: NpmWorkspaces,
}

#[derive(Debug)]
struct WorkspaceMemberGlobs {
    workspaces: Vec<Str>,
}
impl WorkspaceMemberGlobs {
    fn from_pnpm_workspace_yaml(file_with_path: &FileWithPath) -> Result<Self, Error> {
        let workspace: PnpmWorkspace =
            serde_norway::from_slice(strip_bom(file_with_path.content())).map_err(|e| {
                Error::SerdeYaml {
                    file_path: Arc::clone(file_with_path.path()),
                    serde_yaml_error: e,
                }
            })?;
        Ok(Self { workspaces: workspace.packages })
    }

    fn from_npm_workspace_json(file_with_path: &FileWithPath) -> Result<Self, Error> {
        let workspace: NpmWorkspace = serde_json::from_slice(strip_bom(file_with_path.content()))
            .map_err(|e| Error::SerdeJson {
            file_path: Arc::clone(file_with_path.path()),
            serde_json_error: e,
        })?;
        Ok(Self { workspaces: workspace.workspaces.into_packages() })
    }

    /// Converts each member glob into a glob of `package.json` files, paired with whether it is negated.
    fn package_json_patterns(&self) -> impl Iterator<Item = (Str, bool)> + '_ {
        self.workspaces.iter().map(|pattern| {
            // Ported from npm's workspace pattern normalization:
            // https://github.com/npm/map-workspaces/blob/76ea3c852171790e245052e006329de15b09e60e/lib/index.js#L17
            let exclusion_count = pattern.bytes().take_while(|byte| *byte == b'!').count();
            let path = &pattern[exclusion_count..];
            let path_without_optional_dot = path.strip_prefix('.').unwrap_or(path);
            let path = if path_without_optional_dot.starts_with('/') {
                path_without_optional_dot.trim_start_matches('/')
            } else {
                path
            };
            let is_negated = exclusion_count % 2 == 1;

            let mut pattern = Str::with_capacity(pattern.len() + "/package.json".len());
            if is_negated {
                pattern.push('!');
            }
            pattern.push_str(path);
            pattern.push_str(if path.is_empty() || path.ends_with('/') {
                "package.json"
            } else {
                "/package.json"
            });
            (pattern, is_negated)
        })
    }

    /// Checks whether the package at `package_path`, relative to the workspace root, is a member.
    fn includes(&self, package_path: &RelativePath) -> Result<bool, Error> {
        // `get_package_json_paths` never walks into `node_modules`.
        if package_path.as_str().split('/').any(|component| component == "node_modules") {
            return Ok(false);
        }
        let patterns = self.package_json_patterns().map(|(pattern, _)| pattern).collect::<Vec<_>>();
        let package_json_path = vt_str::format!("{}/package.json", package_path.as_str());
        Ok(PathGlobSet::new(&patterns)?.is_match(package_json_path.as_str()))
    }

    fn get_package_json_paths(
        self,
        workspace_root: impl AsRef<AbsolutePath>,
    ) -> Result<impl IntoIterator<Item = AbsolutePathBuf>, Error> {
        let workspace_root = workspace_root.as_ref();
        let mut package_json_paths = HashSet::<AbsolutePathBuf>::default();
        let mut has_negated = false;
        let mut inclusions = Vec::<Str>::new();
        let mut all = Vec::<Str>::new();
        for (pattern, is_negated) in self.package_json_patterns() {
            if is_negated {
                has_negated = true;
            } else {
                inclusions.push(pattern.clone());
            }
            all.push(pattern);
        }
        let glob_patterns = if has_negated { Some(PathGlobSet::new(&all)?) } else { None };

        // TODO: parallelize this
        for inclusion in inclusions {
            let glob = Glob::new(&inclusion)?;
            for entry in
                glob.walk(workspace_root.as_path().to_path_buf()).not("**/node_modules/**")?
            {
                let Ok(entry) = entry else {
                    continue;
                };

                if !entry.file_type().is_file() {
                    continue;
                }

                if let Some(glob_patterns) = glob_patterns.as_ref()
                    && !glob_patterns.is_match(entry.to_candidate_path().as_ref())
                {
                    continue;
                }
                package_json_paths.insert(AbsolutePathBuf::new(entry.into_path()).unwrap());
            }
        }
        let mut package_json_paths = package_json_paths.into_iter().collect::<Vec<_>>();
        package_json_paths.sort_unstable();
        Ok(package_json_paths)
    }
}

#[derive(Debug, Clone)]
pub struct PackageInfo {
    pub package_json: PackageJson,
    pub path: RelativePathBuf,
    pub absolute_path: Arc<AbsolutePath>,
}

type WorkspaceDependency = (Str, DependencyType, Option<Str>);

#[derive(Default)]
struct PackageGraphBuilder {
    link_workspace_packages: bool,
    id_and_deps_by_path: HashMap<RelativePathBuf, (PackageNodeIndex, Vec<WorkspaceDependency>)>,
    name_to_path: HashMap<Str, SmallVec1<[RelativePathBuf; 1]>>,
    graph: DiGraph<PackageInfo, DependencyType, PackageIx>,
    catalogs: WorkspaceCatalogs,
}

impl PackageGraphBuilder {
    fn add_package(
        &mut self,
        package_path: RelativePathBuf,
        absolute_path: Arc<AbsolutePath>,
        package_json: PackageJson,
    ) {
        let deps = package_json
            .get_workspace_dependencies(&self.catalogs, self.link_workspace_packages)
            .collect();
        let package_name = package_json.name.clone();
        let id = self.graph.add_node(PackageInfo {
            package_json,
            path: package_path.clone(),
            absolute_path,
        });

        // Always store by path
        self.id_and_deps_by_path.insert(package_path.clone(), (id, deps));

        // Also maintain name to path mapping for dependency resolution
        match self.name_to_path.entry(package_name) {
            Entry::Vacant(entry) => {
                entry.insert(SmallVec1::new(package_path));
            }
            Entry::Occupied(mut entry) => {
                entry.get_mut().push(package_path);
            }
        }
    }

    fn build(mut self) -> Result<DiGraph<PackageInfo, DependencyType, PackageIx>, Error> {
        for (id, deps) in self.id_and_deps_by_path.values() {
            for (dep_name, dep_type, range) in deps {
                // Skip dependencies on nameless packages (empty string)
                // These can't be referenced anyway
                if dep_name.is_empty() {
                    continue;
                }

                // Resolve dependency name to the packages that satisfy the range
                let Some(dep_paths) = self.name_to_path.get(dep_name) else {
                    // It might be an external package
                    continue;
                };
                // npm, Yarn classic and Bun never link the workspace root for a version range, and link
                // the member when a `workspace:` dependency names both.
                let skip_root =
                    range.is_some() || (self.link_workspace_packages && dep_paths.len() > 1);
                let candidates = dep_paths
                    .iter()
                    .filter(|path| !(skip_root && path.as_str().is_empty()))
                    .filter_map(|path| Some((path, self.id_and_deps_by_path.get(path)?.0)))
                    .filter(|(_, dep_id)| {
                        range.as_ref().is_none_or(|range| {
                            version_satisfies(&self.graph[*dep_id].package_json.version, range)
                        })
                    })
                    .collect::<Vec<_>>();
                if let [(path1, _), (path2, _), ..] = candidates.as_slice() {
                    return Err(Error::DuplicatedPackageName {
                        name: dep_name.clone(),
                        path1: (*path1).clone(),
                        path2: (*path2).clone(),
                    });
                }
                // Skip self-referential edges: a package listing itself as a dependency
                // (e.g. for testing purposes) must not create a cycle in the task graph.
                if let Some((_, dep_id)) = candidates.first()
                    && id != dep_id
                {
                    self.graph.add_edge(*id, *dep_id, *dep_type);
                }
            }
        }
        Ok(self.graph)
    }
}

/// newtype of `DefaultIx` for indices in package graphs
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PackageIx(DefaultIx);
// SAFETY: PackageIx is a newtype over DefaultIx which already implements IndexType correctly
unsafe impl petgraph::graph::IndexType for PackageIx {
    fn new(x: usize) -> Self {
        Self(DefaultIx::new(x))
    }

    fn index(&self) -> usize {
        self.0.index()
    }

    fn max() -> Self {
        Self(<DefaultIx as IndexType>::max())
    }
}

pub type PackageNodeIndex = NodeIndex<PackageIx>;
pub type PackageEdgeIndex = EdgeIndex<DefaultIx>;

/// Discover the workspace from cwd and load the package graph.
///
/// # Errors
/// Returns an error if the workspace cannot be found or the package graph cannot be loaded.
#[tracing::instrument(level = "debug", skip_all)]
pub fn discover_package_graph(
    cwd: impl AsRef<AbsolutePath>,
) -> Result<DiGraph<PackageInfo, DependencyType, PackageIx>, Error> {
    let (workspace_root, _cwd) = find_workspace_root(cwd.as_ref())?;
    load_package_graph(&workspace_root)
}

/// Load the package graph from a discovered workspace.
///
/// # Errors
/// Returns an error if workspace files cannot be read/parsed, or if packages are outside the workspace root.
///
/// # Panics
/// Panics if a `package.json` path has no parent directory (should not happen for valid paths).
#[tracing::instrument(level = "debug", skip_all)]
pub fn load_package_graph(
    workspace_root: &WorkspaceRoot,
) -> Result<DiGraph<PackageInfo, DependencyType, PackageIx>, Error> {
    let mut graph_builder = PackageGraphBuilder::default();
    let member_globs = match &workspace_root.workspace_file {
        WorkspaceFile::PnpmWorkspaceYaml(file_with_path) => {
            let member_globs = WorkspaceMemberGlobs::from_pnpm_workspace_yaml(file_with_path)?;
            graph_builder.catalogs = WorkspaceCatalogs::from_pnpm_workspace_yaml(file_with_path);
            member_globs
        }
        WorkspaceFile::NpmWorkspaceJson(file_with_path) => {
            graph_builder.link_workspace_packages = true;
            WorkspaceMemberGlobs::from_npm_workspace_json(file_with_path)?
        }
        WorkspaceFile::NonWorkspacePackage(file_with_path) => {
            // For non-workspace packages, add the package.json to the graph as a root package
            let package_json: PackageJson =
                serde_json::from_slice(strip_bom(file_with_path.content())).map_err(|e| {
                    Error::SerdeJson {
                        file_path: Arc::clone(file_with_path.path()),
                        serde_json_error: e,
                    }
                })?;
            graph_builder.add_package(
                RelativePathBuf::default(),
                Arc::clone(&workspace_root.path),
                package_json,
            );

            return graph_builder.build();
        }
    };

    let mut has_root_package = false;
    for package_json_path in member_globs.get_package_json_paths(&*workspace_root.path)? {
        let package_json_path: Arc<AbsolutePath> = package_json_path.into();
        let package_json: PackageJson =
            serde_json::from_slice(strip_bom(&fs::read(&*package_json_path)?)).map_err(|e| {
                Error::SerdeJson { file_path: Arc::clone(&package_json_path), serde_json_error: e }
            })?;
        let absolute_path = package_json_path.parent().unwrap();
        let Some(package_path) = absolute_path.strip_prefix(&*workspace_root.path)? else {
            return Err(Error::PackageOutsideWorkspace {
                package_path: package_json_path,
                workspace_root: Arc::clone(&workspace_root.path),
            });
        };

        has_root_package = has_root_package || package_path.as_str().is_empty();
        graph_builder.add_package(package_path, absolute_path.into(), package_json);
    }
    // Always add the root package if member globs do not include it.
    if !has_root_package {
        let package_json_path = workspace_root.path.join("package.json");
        let package_json = match fs::read(&package_json_path) {
            Ok(content) => {
                let package_json_path: Arc<AbsolutePath> = package_json_path.into();
                serde_json::from_slice(strip_bom(&content)).map_err(|e| Error::SerdeJson {
                    file_path: package_json_path,
                    serde_json_error: e,
                })?
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                // No package.json at root - use empty default
                PackageJson::default()
            }
            Err(err) => return Err(err.into()),
        };
        graph_builder.add_package(
            RelativePathBuf::default(),
            Arc::clone(&workspace_root.path),
            package_json,
        );
    }
    graph_builder.build()
}

#[cfg(test)]
mod tests {
    use std::fs;

    use petgraph::visit::EdgeRef;
    use rustc_hash::FxHashSet;
    use tempfile::TempDir;

    use super::*;

    #[test]
    fn test_get_package_graph_single_package() {
        let temp_dir = TempDir::new().unwrap();
        let temp_dir_path = AbsolutePath::new(temp_dir.path()).unwrap();

        // Create a single package.json without workspaces
        let package_json = serde_json::json!({
            "name": "my-app",
            "dependencies": {
                "react": "^18.0.0"
            },
            "devDependencies": {
                "typescript": "^5.0.0"
            }
        });
        fs::write(temp_dir_path.join("package.json"), package_json.to_string()).unwrap();

        let graph = discover_package_graph(temp_dir_path).unwrap();

        // Should have exactly 1 node (the single package)
        assert_eq!(graph.node_count(), 1);
        assert_eq!(graph.edge_count(), 0);

        let node = graph.node_weight(NodeIndex::new(0)).unwrap();
        assert_eq!(node.package_json.name, "my-app");
        assert_eq!(node.path.as_str(), "");
    }

    #[test]
    fn test_strip_bom() {
        // Leading UTF-8 BOM is stripped.
        assert_eq!(strip_bom(b"\xEF\xBB\xBF{}"), b"{}");
        // Content without a BOM is returned unchanged.
        assert_eq!(strip_bom(b"{}"), b"{}");
        // Only a leading BOM is stripped, not occurrences elsewhere.
        assert_eq!(strip_bom(b"{}\xEF\xBB\xBF"), b"{}\xEF\xBB\xBF");
        // Empty input is handled.
        assert_eq!(strip_bom(b""), b"");
    }

    /// Regression test for <https://github.com/voidzero-dev/vite-plus/issues/1357>
    /// follow-up: a `package.json` written with a UTF-8 BOM (e.g. by some
    /// editors on Windows) must still parse instead of failing the whole graph.
    #[test]
    fn test_get_package_graph_package_json_with_bom() {
        let temp_dir = TempDir::new().unwrap();
        let temp_dir_path = AbsolutePath::new(temp_dir.path()).unwrap();

        // pnpm workspace so package.json files are read via `fs::read` + parse.
        let workspace_yaml = "packages:\n  - \"packages/*\"\n";
        fs::write(temp_dir_path.join("pnpm-workspace.yaml"), workspace_yaml).unwrap();

        // Root package.json with a BOM.
        let root_package = serde_json::json!({ "name": "monorepo-root", "private": true });
        let mut root_bytes = b"\xEF\xBB\xBF".to_vec();
        root_bytes.extend_from_slice(root_package.to_string().as_bytes());
        fs::write(temp_dir_path.join("package.json"), root_bytes).unwrap();

        // Member package.json with a BOM.
        fs::create_dir_all(temp_dir_path.join("packages/pkg-a")).unwrap();
        let pkg_a = serde_json::json!({ "name": "pkg-a" });
        let mut pkg_a_bytes = b"\xEF\xBB\xBF".to_vec();
        pkg_a_bytes.extend_from_slice(pkg_a.to_string().as_bytes());
        fs::write(temp_dir_path.join("packages/pkg-a/package.json"), pkg_a_bytes).unwrap();

        let graph = discover_package_graph(temp_dir_path).unwrap();

        // Both the root and the member package should be present.
        assert_eq!(graph.node_count(), 2);
        let names: FxHashSet<_> =
            graph.node_weights().map(|n| n.package_json.name.as_str()).collect();
        assert!(names.contains("monorepo-root"));
        assert!(names.contains("pkg-a"));
    }

    #[test]
    fn test_get_package_graph_pnpm_workspace_yaml_with_bom() {
        let temp_dir = TempDir::new().unwrap();
        let temp_dir_path = AbsolutePath::new(temp_dir.path()).unwrap();

        // pnpm-workspace.yaml with a leading BOM.
        let mut yaml_bytes = b"\xEF\xBB\xBF".to_vec();
        yaml_bytes.extend_from_slice(b"packages:\n  - \"packages/*\"\n");
        fs::write(temp_dir_path.join("pnpm-workspace.yaml"), yaml_bytes).unwrap();

        let root_package = serde_json::json!({ "name": "monorepo-root", "private": true });
        fs::write(temp_dir_path.join("package.json"), root_package.to_string()).unwrap();

        fs::create_dir_all(temp_dir_path.join("packages/pkg-a")).unwrap();
        let pkg_a = serde_json::json!({ "name": "pkg-a" });
        fs::write(temp_dir_path.join("packages/pkg-a/package.json"), pkg_a.to_string()).unwrap();

        let graph = discover_package_graph(temp_dir_path).unwrap();
        assert_eq!(graph.node_count(), 2);
        let names: FxHashSet<_> =
            graph.node_weights().map(|n| n.package_json.name.as_str()).collect();
        assert!(names.contains("monorepo-root"));
        assert!(names.contains("pkg-a"));
    }

    #[test]
    fn test_get_package_graph_single_package_with_bom() {
        let temp_dir = TempDir::new().unwrap();
        let temp_dir_path = AbsolutePath::new(temp_dir.path()).unwrap();

        // Single non-workspace package.json with a BOM (NonWorkspacePackage path).
        let package_json = serde_json::json!({ "name": "my-app" });
        let mut bytes = b"\xEF\xBB\xBF".to_vec();
        bytes.extend_from_slice(package_json.to_string().as_bytes());
        fs::write(temp_dir_path.join("package.json"), bytes).unwrap();

        let graph = discover_package_graph(temp_dir_path).unwrap();
        assert_eq!(graph.node_count(), 1);
        assert_eq!(graph.node_weight(NodeIndex::new(0)).unwrap().package_json.name, "my-app");
    }

    #[test]
    fn test_get_package_graph_pnpm_workspace() {
        let temp_dir = TempDir::new().unwrap();
        let temp_dir_path = AbsolutePath::new(temp_dir.path()).unwrap();

        // Create pnpm-workspace.yaml
        let workspace_yaml = r#"packages:
  - "packages/*"
"#;
        fs::write(temp_dir_path.join("pnpm-workspace.yaml"), workspace_yaml).unwrap();

        // Create root package.json
        let root_package = serde_json::json!({
            "name": "monorepo-root",
            "private": true
        });
        fs::write(temp_dir_path.join("package.json"), root_package.to_string()).unwrap();

        // Create packages directory
        fs::create_dir_all(temp_dir_path.join("packages")).unwrap();

        // Create package A
        fs::create_dir_all(temp_dir_path.join("packages/pkg-a")).unwrap();
        // pnpm links a workspace package for a semver range only with `linkWorkspacePackages`
        let pkg_a = serde_json::json!({
            "name": "pkg-a",
            "dependencies": {
                "pkg-b": "*"
            }
        });
        fs::write(temp_dir_path.join("packages/pkg-a/package.json"), pkg_a.to_string()).unwrap();

        // Create package B that depends on A
        fs::create_dir_all(temp_dir_path.join("packages/pkg-b")).unwrap();
        let pkg_b = serde_json::json!({
            "name": "pkg-b",
            "dependencies": {
                "pkg-a": "workspace:*"
            }
        });
        fs::write(temp_dir_path.join("packages/pkg-b/package.json"), pkg_b.to_string()).unwrap();

        let graph = discover_package_graph(temp_dir_path).unwrap();

        // Should have 3 nodes: root + pkg-a + pkg-b
        assert_eq!(graph.node_count(), 3);
        // Should have 1 edge: pkg-b -> pkg-a
        assert_eq!(graph.edge_count(), 1);

        // Verify the dependency edge exists
        let mut found_edge = false;
        for edge_ref in graph.edge_references() {
            let source = &graph[edge_ref.source()];
            let target = &graph[edge_ref.target()];
            if source.package_json.name == "pkg-b" && target.package_json.name == "pkg-a" {
                found_edge = true;
                assert_eq!(*edge_ref.weight(), DependencyType::Normal);
            }
        }
        assert!(found_edge, "Should have found edge from pkg-b to pkg-a");
    }

    #[test]
    fn test_get_package_graph_workspace_exclusions() {
        let temp_dir = TempDir::new().unwrap();
        let temp_dir_path = AbsolutePath::new(temp_dir.path()).unwrap();
        let workspace_yaml = r#"packages:
  - "packages/*"
  - "!packages/excluded*"
"#;
        fs::write(temp_dir_path.join("pnpm-workspace.yaml"), workspace_yaml).unwrap();

        // Create packages directory
        fs::create_dir_all(temp_dir_path.join("packages")).unwrap();

        // Create included package
        fs::create_dir_all(temp_dir_path.join("packages/included")).unwrap();
        let included = serde_json::json!({
            "name": "included-pkg"
        });
        fs::write(temp_dir_path.join("packages/included/package.json"), included.to_string())
            .unwrap();

        // Create excluded package
        fs::create_dir_all(temp_dir_path.join("packages/excluded-test")).unwrap();
        let excluded = serde_json::json!({
            "name": "excluded-pkg"
        });
        fs::write(temp_dir_path.join("packages/excluded-test/package.json"), excluded.to_string())
            .unwrap();

        let graph = discover_package_graph(temp_dir_path).unwrap();

        // Should have the included package
        let mut found_included = false;
        let mut found_excluded = false;
        for node in graph.node_weights() {
            if node.package_json.name == "included-pkg" {
                found_included = true;
            }
            if node.package_json.name == "excluded-pkg" {
                found_excluded = true;
            }
        }
        assert!(found_included, "Should have found included package");
        assert!(!found_excluded, "Should not have found excluded package");
    }

    #[test]
    fn test_get_package_graph_workspace_ignores_node_modules() {
        let temp_dir = TempDir::new().unwrap();
        let temp_dir_path = AbsolutePath::new(temp_dir.path()).unwrap();
        fs::write(
            temp_dir_path.join("package.json"),
            r#"{"name":"root","workspaces":["samples/**"]}"#,
        )
        .unwrap();
        fs::create_dir_all(temp_dir_path.join("samples/app/node_modules/dependency")).unwrap();
        fs::write(temp_dir_path.join("samples/app/package.json"), r#"{"name":"app"}"#).unwrap();
        fs::write(
            temp_dir_path.join("samples/app/node_modules/dependency/package.json"),
            r#"{"name":"dependency"}"#,
        )
        .unwrap();

        let graph = discover_package_graph(temp_dir_path).unwrap();
        let package_names: HashSet<_> =
            graph.node_weights().map(|package| package.package_json.name.as_str()).collect();

        assert_eq!(package_names, HashSet::from_iter(["root", "app"]));
    }

    #[test]
    fn test_get_package_graph_workspace_work_with_last_match_wins() {
        let temp_dir = TempDir::new().unwrap();
        let temp_dir_path = AbsolutePath::new(temp_dir.path()).unwrap();
        let workspace_yaml = r#"packages:
  - "packages/**"
  - "!packages/excluded/**"
  - "packages/excluded/a"
"#;
        fs::write(temp_dir_path.join("pnpm-workspace.yaml"), workspace_yaml).unwrap();

        // Create packages directory
        fs::create_dir_all(temp_dir_path.join("packages")).unwrap();

        // Create included package
        fs::create_dir_all(temp_dir_path.join("packages/included")).unwrap();
        let included = serde_json::json!({
            "name": "included-pkg"
        });
        fs::write(temp_dir_path.join("packages/included/package.json"), included.to_string())
            .unwrap();

        // Create excluded package b
        fs::create_dir_all(temp_dir_path.join("packages/excluded/b")).unwrap();
        let excluded = serde_json::json!({
            "name": "excluded-b"
        });
        fs::write(temp_dir_path.join("packages/excluded/b/package.json"), excluded.to_string())
            .unwrap();

        // Create included package a
        fs::create_dir_all(temp_dir_path.join("packages/excluded/a")).unwrap();
        let excluded = serde_json::json!({
            "name": "excluded-a"
        });
        fs::write(temp_dir_path.join("packages/excluded/a/package.json"), excluded.to_string())
            .unwrap();

        let graph = discover_package_graph(temp_dir_path).unwrap();

        // Should have the included package
        let mut found_included = false;
        let mut found_b = false;
        let mut found_a = false;
        for node in graph.node_weights() {
            if node.package_json.name == "included-pkg" {
                found_included = true;
            }
            if node.package_json.name == "excluded-b" {
                found_b = true;
            }
            if node.package_json.name == "excluded-a" {
                found_a = true;
            }
        }
        assert!(found_included, "Should have found included package");
        assert!(!found_b, "Should not have found excluded package b");
        assert!(found_a, "Should have found included package a");
    }

    #[test]
    fn test_get_package_graph_dev_and_peer_deps() {
        let temp_dir = TempDir::new().unwrap();
        let temp_dir_path = AbsolutePath::new(temp_dir.path()).unwrap();

        // Create pnpm-workspace.yaml
        let workspace_yaml = r#"packages:
  - "packages/*"
"#;
        fs::write(temp_dir_path.join("pnpm-workspace.yaml"), workspace_yaml).unwrap();

        // Create packages directory
        fs::create_dir_all(temp_dir_path.join("packages")).unwrap();

        // Create package A
        fs::create_dir_all(temp_dir_path.join("packages/pkg-a")).unwrap();
        let pkg_a = serde_json::json!({
            "name": "pkg-a"
        });
        fs::write(temp_dir_path.join("packages/pkg-a/package.json"), pkg_a.to_string()).unwrap();

        // Create package B
        fs::create_dir_all(temp_dir_path.join("packages/pkg-b")).unwrap();
        let pkg_b = serde_json::json!({
            "name": "pkg-b"
        });
        fs::write(temp_dir_path.join("packages/pkg-b/package.json"), pkg_b.to_string()).unwrap();

        // Create package C that depends on A and B with different types
        fs::create_dir_all(temp_dir_path.join("packages/pkg-c")).unwrap();
        let pkg_c = serde_json::json!({
            "name": "pkg-c",
            "dependencies": {
                "pkg-a": "workspace:*"
            },
            "devDependencies": {
                "pkg-b": "workspace:^1.0.0"
            }
        });
        fs::write(temp_dir_path.join("packages/pkg-c/package.json"), pkg_c.to_string()).unwrap();

        let graph = discover_package_graph(temp_dir_path).unwrap();

        // Should have correct edge types
        let mut found_normal_dep = false;
        let mut found_dev_dep = false;
        for edge_ref in graph.edge_references() {
            let source = &graph[edge_ref.source()];
            let target = &graph[edge_ref.target()];

            if source.package_json.name == "pkg-c" && target.package_json.name == "pkg-a" {
                assert_eq!(*edge_ref.weight(), DependencyType::Normal);
                found_normal_dep = true;
            }
            if source.package_json.name == "pkg-c" && target.package_json.name == "pkg-b" {
                assert_eq!(*edge_ref.weight(), DependencyType::Dev);
                found_dev_dep = true;
            }
        }
        assert!(found_normal_dep, "Should have found normal dependency");
        assert!(found_dev_dep, "Should have found dev dependency");
    }

    #[test]
    fn test_get_package_graph_duplicate_names() {
        let temp_dir = TempDir::new().unwrap();
        let temp_dir_path = AbsolutePath::new(temp_dir.path()).unwrap();

        // Create pnpm-workspace.yaml
        let workspace_yaml = r#"packages:
  - "packages/*"
"#;
        fs::write(temp_dir_path.join("pnpm-workspace.yaml"), workspace_yaml).unwrap();

        // Create packages directory
        fs::create_dir_all(temp_dir_path.join("packages")).unwrap();

        // Create first package with name "duplicate"
        fs::create_dir_all(temp_dir_path.join("packages/pkg-1")).unwrap();
        let pkg_1 = serde_json::json!({
            "name": "duplicate"
        });
        fs::write(temp_dir_path.join("packages/pkg-1/package.json"), pkg_1.to_string()).unwrap();

        // Create second package with same name "duplicate"
        fs::create_dir_all(temp_dir_path.join("packages/pkg-2")).unwrap();
        let pkg_2 = serde_json::json!({
            "name": "duplicate"
        });
        fs::write(temp_dir_path.join("packages/pkg-2/package.json"), pkg_2.to_string()).unwrap();

        // duplicate package names is allowed.
        let result = discover_package_graph(temp_dir_path);
        assert!(result.is_ok());
    }

    #[test]
    fn npm_workspace_root_sharing_a_member_name() {
        let temp_dir = TempDir::new().unwrap();
        let root = AbsolutePath::new(temp_dir.path()).unwrap();
        for (dir, package_json) in [
            (
                "",
                serde_json::json!({ "name": "lib", "version": "0.9.0", "workspaces": ["packages/*"] }),
            ),
            ("packages/lib", serde_json::json!({ "name": "lib", "version": "1.0.0" })),
            (
                "packages/app",
                serde_json::json!({ "name": "app", "dependencies": { "lib": "^1.0.0" } }),
            ),
            (
                "packages/old",
                serde_json::json!({ "name": "old", "dependencies": { "lib": "^0.9.0" } }),
            ),
        ] {
            fs::create_dir_all(root.join(dir)).unwrap();
            fs::write(root.join(dir).join("package.json"), package_json.to_string()).unwrap();
        }

        let graph = discover_package_graph(root).unwrap();
        let edges: Vec<_> = graph
            .edge_references()
            .map(|edge| (graph[edge.source()].path.as_str(), graph[edge.target()].path.as_str()))
            .collect();
        assert_eq!(edges, [("packages/app", "packages/lib")]);
    }

    #[test]
    fn npm_workspace_links_root_only_for_workspace_protocol() {
        let temp_dir = TempDir::new().unwrap();
        let root = AbsolutePath::new(temp_dir.path()).unwrap();
        for (dir, package_json) in [
            (
                "",
                serde_json::json!({
                    "name": "lib",
                    "version": "1.0.0",
                    "workspaces": ["packages/*"],
                    "devDependencies": { "plugin": "^1.0.0" }
                }),
            ),
            (
                "packages/plugin",
                serde_json::json!({
                    "name": "plugin",
                    "version": "1.0.0",
                    "peerDependencies": { "lib": "^1.0.0" }
                }),
            ),
            (
                "packages/app",
                serde_json::json!({ "name": "app", "dependencies": { "lib": "workspace:*" } }),
            ),
        ] {
            fs::create_dir_all(root.join(dir)).unwrap();
            fs::write(root.join(dir).join("package.json"), package_json.to_string()).unwrap();
        }

        let graph = discover_package_graph(root).unwrap();
        let mut edges: Vec<_> = graph
            .edge_references()
            .map(|edge| (graph[edge.source()].path.as_str(), graph[edge.target()].path.as_str()))
            .collect();
        edges.sort_unstable();
        assert_eq!(edges, [("", "packages/plugin"), ("packages/app", "")]);
    }

    #[test]
    fn package_json_ignores_non_string_version() {
        for version in ["null", "1", "{}"] {
            let json = vt_str::format!(r#"{{"name":"a","version":{version}}}"#);
            let package_json: PackageJson = serde_json::from_str(&json).unwrap();
            assert_eq!(package_json.name, "a");
            assert_eq!(package_json.version, "");
        }
    }

    #[test]
    fn test_get_package_graph_nameless_packages() {
        let temp_dir = TempDir::new().unwrap();
        let temp_dir_path = AbsolutePath::new(temp_dir.path()).unwrap();

        // Create pnpm-workspace.yaml
        let workspace_yaml = r#"packages:
  - "packages/*"
"#;
        fs::write(temp_dir_path.join("pnpm-workspace.yaml"), workspace_yaml).unwrap();

        // Create packages directory
        fs::create_dir_all(temp_dir_path.join("packages")).unwrap();

        // Create package without name
        fs::create_dir_all(temp_dir_path.join("packages/nameless")).unwrap();
        let nameless = serde_json::json!({
            "dependencies": {
                "some-lib": "^1.0.0"
            }
        });
        fs::write(temp_dir_path.join("packages/nameless/package.json"), nameless.to_string())
            .unwrap();

        // Create package that tries to depend on nameless package
        fs::create_dir_all(temp_dir_path.join("packages/pkg-a")).unwrap();
        let pkg_a = serde_json::json!({
            "name": "pkg-a",
            "dependencies": {
                "": "workspace:*"  // Trying to depend on nameless package
            }
        });
        fs::write(temp_dir_path.join("packages/pkg-a/package.json"), pkg_a.to_string()).unwrap();

        let graph = discover_package_graph(temp_dir_path).unwrap();

        // Should have 3 nodes (nameless, pkg-a, root) but no edges (nameless package can't be referenced)
        assert_eq!(graph.node_count(), 3);
        assert_eq!(graph.edge_count(), 0);
    }

    #[test]
    fn test_get_package_graph_workspace_protocol_with_version() {
        let temp_dir = TempDir::new().unwrap();
        let temp_dir_path = AbsolutePath::new(temp_dir.path()).unwrap();

        // Create pnpm-workspace.yaml
        let workspace_yaml = r#"packages:
  - "packages/*"
"#;
        fs::write(temp_dir_path.join("pnpm-workspace.yaml"), workspace_yaml).unwrap();

        // Create packages directory
        fs::create_dir_all(temp_dir_path.join("packages")).unwrap();

        // Create package A
        fs::create_dir_all(temp_dir_path.join("packages/pkg-a")).unwrap();
        let pkg_a = serde_json::json!({
            "name": "@scope/pkg-a",
            "version": "1.0.0"
        });
        fs::write(temp_dir_path.join("packages/pkg-a/package.json"), pkg_a.to_string()).unwrap();

        // Create package B that depends on A with specific workspace version
        fs::create_dir_all(temp_dir_path.join("packages/pkg-b")).unwrap();
        let pkg_b = serde_json::json!({
            "name": "pkg-b",
            "dependencies": {
                "@scope/pkg-a": "workspace:@scope/pkg-a@^1.0.0"
            }
        });
        fs::write(temp_dir_path.join("packages/pkg-b/package.json"), pkg_b.to_string()).unwrap();

        let graph = discover_package_graph(temp_dir_path).unwrap();

        // Should correctly parse workspace protocol with version
        let mut found_edge = false;
        for edge_ref in graph.edge_references() {
            let source = &graph[edge_ref.source()];
            let target = &graph[edge_ref.target()];
            if source.package_json.name == "pkg-b" && target.package_json.name == "@scope/pkg-a" {
                found_edge = true;
            }
        }
        assert!(found_edge, "Should have found edge from pkg-b to @scope/pkg-a");
    }

    fn pnpm_catalog_test_graph(catalogs: &str) -> DiGraph<PackageInfo, DependencyType, PackageIx> {
        let temp_dir = TempDir::new().unwrap();
        let root = AbsolutePath::new(temp_dir.path()).unwrap();
        fs::write(
            root.join("pnpm-workspace.yaml"),
            vt_str::format!("packages: [\"packages/*\"]\n{catalogs}").as_bytes(),
        )
        .unwrap();
        let app = root.join("packages/app");
        fs::create_dir_all(&app).unwrap();
        fs::write(
            app.join("package.json"),
            serde_json::json!({
                "name": "app",
                "dependencies": {
                    "direct-lib": "workspace:*",
                    "lib": "catalog:",
                    "named-lib": "catalog:local",
                    "registry-lib": "catalog:registry"
                }
            })
            .to_string(),
        )
        .unwrap();
        for name in ["lib", "direct-lib", "named-lib", "registry-lib"] {
            let package = root.join(vt_str::format!("packages/{name}"));
            fs::create_dir_all(&package).unwrap();
            fs::write(
                package.join("package.json"),
                serde_json::json!({ "name": name }).to_string(),
            )
            .unwrap();
        }
        discover_package_graph(&app).unwrap()
    }

    #[test]
    fn test_get_package_graph_pnpm_catalogs() {
        for catalogs in [
            r#"catalog: { lib: "workspace:*" }
catalogs:
  local: { named-lib: "workspace:*" }
  registry: { registry-lib: "^1.0.0" }
"#,
            r#"catalogs:
  default: { lib: "workspace:*", registry-lib: "workspace:*" }
  local: { named-lib: "workspace:*" }
  registry: { registry-lib: "^1.0.0" }
"#,
            r#"shared: &shared { lib: "workspace:*" }
extra: &extra { named-lib: "workspace:*" }
catalog:
  <<: *shared
catalogs:
  local:
    <<: [*extra]
  registry: { registry-lib: "^1.0.0" }
"#,
        ] {
            let graph = pnpm_catalog_test_graph(catalogs);
            let mut targets = graph
                .edge_references()
                .map(|edge| graph[edge.target()].package_json.name.as_str())
                .collect::<Vec<_>>();
            targets.sort_unstable();
            assert_eq!(targets, ["direct-lib", "lib", "named-lib"]);
        }
    }

    #[test]
    fn test_get_package_graph_pnpm_catalog_default_alias_and_dep_types() {
        let temp_dir = TempDir::new().unwrap();
        let root = AbsolutePath::new(temp_dir.path()).unwrap();
        fs::write(
            root.join("pnpm-workspace.yaml"),
            r#"packages: ["packages/*"]
catalog:
  aliased-lib: "workspace:lib@*"
  dev-lib: "workspace:*"
  peer-lib: "workspace:*"
"#,
        )
        .unwrap();
        let app = root.join("packages/app");
        fs::create_dir_all(&app).unwrap();
        fs::write(
            app.join("package.json"),
            serde_json::json!({
                "name": "app",
                "dependencies": {
                    "aliased-lib": "catalog:default"
                },
                "devDependencies": {
                    "dev-lib": "catalog:"
                },
                "peerDependencies": {
                    "peer-lib": "catalog: default "
                }
            })
            .to_string(),
        )
        .unwrap();
        for name in ["lib", "dev-lib", "peer-lib"] {
            let package = root.join(vt_str::format!("packages/{name}"));
            fs::create_dir_all(&package).unwrap();
            fs::write(
                package.join("package.json"),
                serde_json::json!({ "name": name }).to_string(),
            )
            .unwrap();
        }

        let graph = discover_package_graph(&app).unwrap();
        let mut edges = graph
            .edge_references()
            .map(|edge| (graph[edge.target()].package_json.name.as_str(), *edge.weight()))
            .collect::<Vec<_>>();
        edges.sort_unstable_by_key(|(name, _)| *name);
        assert_eq!(
            edges,
            [
                ("dev-lib", DependencyType::Dev),
                ("lib", DependencyType::Normal),
                ("peer-lib", DependencyType::Peer),
            ]
        );
    }

    #[test]
    fn test_get_package_graph_ignores_unreadable_pnpm_catalogs() {
        for catalogs in [
            r#"a: &a { lib: "workspace:*" }
b: &b { registry-lib: "^1.0.0" }
catalog:
  <<: *a
  <<: *b
catalogs:
  local: { named-lib: "workspace:*" }
"#,
            r#"a: &a { named-lib: "workspace:*" }
b: &b { registry-lib: "^1.0.0" }
catalog: { lib: "workspace:*" }
catalogs:
  local:
    <<: *a
    <<: *b
"#,
        ] {
            let graph = pnpm_catalog_test_graph(catalogs);
            assert_eq!(graph.edge_count(), 1);
            let edge = graph.edge_references().next().unwrap();
            assert_eq!(graph[edge.target()].package_json.name, "direct-lib");
        }
    }

    #[test]
    fn test_get_package_graph_circular_dependencies() {
        let temp_dir = TempDir::new().unwrap();
        let temp_dir_path = AbsolutePath::new(temp_dir.path()).unwrap();

        // Create pnpm-workspace.yaml
        let workspace_yaml = r#"packages:
  - "packages/*"
"#;
        fs::write(temp_dir_path.join("pnpm-workspace.yaml"), workspace_yaml).unwrap();

        // Create packages directory
        fs::create_dir_all(temp_dir_path.join("packages")).unwrap();

        // Create package A that depends on B
        fs::create_dir_all(temp_dir_path.join("packages/pkg-a")).unwrap();
        let pkg_a = serde_json::json!({
            "name": "pkg-a",
            "dependencies": {
                "pkg-b": "workspace:*"
            }
        });
        fs::write(temp_dir_path.join("packages/pkg-a/package.json"), pkg_a.to_string()).unwrap();

        // Create package B that depends on A (circular)
        fs::create_dir_all(temp_dir_path.join("packages/pkg-b")).unwrap();
        let pkg_b = serde_json::json!({
            "name": "pkg-b",
            "dependencies": {
                "pkg-a": "workspace:*"
            }
        });
        fs::write(temp_dir_path.join("packages/pkg-b/package.json"), pkg_b.to_string()).unwrap();

        let graph = discover_package_graph(temp_dir_path).unwrap();

        // Should have 3 nodes (pkg-a, pkg-b, root) and 2 edges (circular between a and b)
        assert_eq!(graph.node_count(), 3);
        assert_eq!(graph.edge_count(), 2);

        // Verify both edges exist
        let mut found_a_to_b = false;
        let mut found_b_to_a = false;
        for edge_ref in graph.edge_references() {
            let source = &graph[edge_ref.source()];
            let target = &graph[edge_ref.target()];

            if source.package_json.name == "pkg-a" && target.package_json.name == "pkg-b" {
                found_a_to_b = true;
            }
            if source.package_json.name == "pkg-b" && target.package_json.name == "pkg-a" {
                found_b_to_a = true;
            }
        }
        assert!(found_a_to_b && found_b_to_a, "Should have found circular dependencies");
    }

    #[test]
    fn test_get_package_graph_missing_root_package_with_globs() {
        let temp_dir = TempDir::new().unwrap();
        let temp_dir_path = AbsolutePath::new(temp_dir.path()).unwrap();

        // Create pnpm-workspace.yaml that doesn't include root
        let workspace_yaml = r#"packages:
  - "packages/*"
"#;
        fs::write(temp_dir_path.join("pnpm-workspace.yaml"), workspace_yaml).unwrap();

        // Create root package.json that won't be included by glob
        let root_package = serde_json::json!({
            "name": "root",
            "private": true
        });
        fs::write(temp_dir_path.join("package.json"), root_package.to_string()).unwrap();

        // Create packages directory with one package
        fs::create_dir_all(temp_dir_path.join("packages/pkg-a")).unwrap();
        let pkg_a = serde_json::json!({
            "name": "pkg-a"
        });
        fs::write(temp_dir_path.join("packages/pkg-a/package.json"), pkg_a.to_string()).unwrap();

        let graph = discover_package_graph(temp_dir_path).unwrap();

        // Should have both root and pkg-a (root added automatically)
        assert_eq!(graph.node_count(), 2);

        let mut found_root = false;
        let mut found_pkg_a = false;
        for node in graph.node_weights() {
            if node.package_json.name == "root" && node.path.as_str() == "" {
                found_root = true;
            }
            if node.package_json.name == "pkg-a" {
                found_pkg_a = true;
            }
        }
        assert!(found_root, "Should have found root package");
        assert!(found_pkg_a, "Should have found pkg-a");
    }

    #[test]
    fn test_get_package_graph_npm_workspace() {
        let temp_dir = TempDir::new().unwrap();
        let temp_dir_path = AbsolutePath::new(temp_dir.path()).unwrap();

        // Create package.json with workspaces field (npm workspace)
        let root_package = serde_json::json!({
            "name": "npm-monorepo",
            "private": true,
            "workspaces": ["./packages/*", "./apps/*"]
        });
        fs::write(temp_dir_path.join("package.json"), root_package.to_string()).unwrap();

        // Create packages directory structure
        fs::create_dir_all(temp_dir_path.join("packages")).unwrap();
        fs::create_dir_all(temp_dir_path.join("apps")).unwrap();

        // Create shared library package
        fs::create_dir_all(temp_dir_path.join("packages/shared")).unwrap();
        let shared_pkg = serde_json::json!({
            "name": "@myorg/shared",
            "version": "1.0.0"
        });
        fs::write(temp_dir_path.join("packages/shared/package.json"), shared_pkg.to_string())
            .unwrap();

        // Create UI library that depends on shared
        fs::create_dir_all(temp_dir_path.join("packages/ui")).unwrap();
        let ui_pkg = serde_json::json!({
            "name": "@myorg/ui",
            "version": "1.0.0",
            "dependencies": {
                "@myorg/shared": "workspace:*"
            }
        });
        fs::write(temp_dir_path.join("packages/ui/package.json"), ui_pkg.to_string()).unwrap();

        // Create app that depends on both packages
        fs::create_dir_all(temp_dir_path.join("apps/web")).unwrap();
        let web_app = serde_json::json!({
            "name": "web-app",
            "version": "0.1.0",
            "dependencies": {
                "@myorg/shared": "workspace:*",
                "@myorg/ui": "workspace:^1.0.0"
            }
        });
        fs::write(temp_dir_path.join("apps/web/package.json"), web_app.to_string()).unwrap();

        let graph = discover_package_graph(temp_dir_path).unwrap();

        // Should have 4 nodes: root + shared + ui + web-app
        assert_eq!(graph.node_count(), 4);

        // Verify packages were found
        let mut packages_found = FxHashSet::<Str>::default();
        for node in graph.node_weights() {
            packages_found.insert(node.package_json.name.clone());
        }
        assert!(packages_found.contains("npm-monorepo"));
        assert!(packages_found.contains("@myorg/shared"));
        assert!(packages_found.contains("@myorg/ui"));
        assert!(packages_found.contains("web-app"));

        // Verify dependency edges
        let mut found_ui_to_shared = false;
        let mut found_web_to_shared = false;
        let mut found_web_to_ui = false;

        for edge_ref in graph.edge_references() {
            let source = &graph[edge_ref.source()];
            let target = &graph[edge_ref.target()];

            if source.package_json.name == "@myorg/ui"
                && target.package_json.name == "@myorg/shared"
            {
                found_ui_to_shared = true;
            }
            if source.package_json.name == "web-app" && target.package_json.name == "@myorg/shared"
            {
                found_web_to_shared = true;
            }
            if source.package_json.name == "web-app" && target.package_json.name == "@myorg/ui" {
                found_web_to_ui = true;
            }
        }

        assert!(found_ui_to_shared, "UI should depend on shared");
        assert!(found_web_to_shared, "Web app should depend on shared");
        assert!(found_web_to_ui, "Web app should depend on UI");
    }

    #[test]
    fn test_get_package_graph_npm_workspace_with_root_relative_prefixes() {
        let temp_dir = TempDir::new().unwrap();
        let temp_dir_path = AbsolutePath::new(temp_dir.path()).unwrap();

        let root_package = serde_json::json!({
            "name": "npm-monorepo",
            "private": true,
            "workspaces": [
                "./packages/single-slash",
                ".//packages/double-slash",
                ".///packages/triple-slash",
                "/packages/rooted",
                "//packages/double-rooted",
                "!.///packages/excluded",
                "!!./packages/even-negations",
                "./packages/odd-negations",
                "!!!.//packages/odd-negations"
            ]
        });
        fs::write(temp_dir_path.join("package.json"), root_package.to_string()).unwrap();

        let package_names = [
            "single-slash",
            "double-slash",
            "triple-slash",
            "rooted",
            "double-rooted",
            "even-negations",
        ];
        for package_name in package_names.iter().copied().chain(["excluded", "odd-negations"]) {
            let package_path = temp_dir_path.join("packages").join(package_name);
            fs::create_dir_all(&package_path).unwrap();
            fs::write(
                package_path.join("package.json"),
                serde_json::json!({ "name": package_name }).to_string(),
            )
            .unwrap();
        }

        let graph = discover_package_graph(temp_dir_path).unwrap();
        let packages_found: FxHashSet<_> =
            graph.node_weights().map(|node| node.package_json.name.as_str()).collect();

        assert_eq!(graph.node_count(), package_names.len() + 1);
        assert!(packages_found.contains("npm-monorepo"));
        for package_name in package_names {
            assert!(packages_found.contains(package_name), "Should have found {package_name}");
        }
        assert!(!packages_found.contains("excluded"));
        assert!(!packages_found.contains("odd-negations"));
    }

    #[test]
    fn test_get_package_graph_yarn_workspace() {
        let temp_dir = TempDir::new().unwrap();
        let temp_dir_path = AbsolutePath::new(temp_dir.path()).unwrap();

        // Create package.json with workspaces field (yarn workspace)
        // Using the simple array format which is compatible with both yarn and npm
        let root_package = serde_json::json!({
            "name": "yarn-monorepo",
            "private": true,
            "workspaces": ["packages/*"]
        });
        fs::write(temp_dir_path.join("package.json"), root_package.to_string()).unwrap();

        // Create packages directory
        fs::create_dir_all(temp_dir_path.join("packages")).unwrap();

        // Create core package
        fs::create_dir_all(temp_dir_path.join("packages/core")).unwrap();
        let core_pkg = serde_json::json!({
            "name": "core",
            "version": "2.0.0"
        });
        fs::write(temp_dir_path.join("packages/core/package.json"), core_pkg.to_string()).unwrap();

        // Create utils package that has peer dependency on core
        fs::create_dir_all(temp_dir_path.join("packages/utils")).unwrap();
        let utils_pkg = serde_json::json!({
            "name": "utils",
            "version": "1.5.0",
            "peerDependencies": {
                "core": "workspace:^2.0.0"
            }
        });
        fs::write(temp_dir_path.join("packages/utils/package.json"), utils_pkg.to_string())
            .unwrap();

        // Create cli package that depends on both
        fs::create_dir_all(temp_dir_path.join("packages/cli")).unwrap();
        let cli_pkg = serde_json::json!({
            "name": "cli-tool",
            "version": "0.5.0",
            "dependencies": {
                "core": "workspace:*"
            },
            "devDependencies": {
                "utils": "workspace:*"
            }
        });
        fs::write(temp_dir_path.join("packages/cli/package.json"), cli_pkg.to_string()).unwrap();

        let graph = discover_package_graph(temp_dir_path).unwrap();

        // Should have 4 nodes: root + core + utils + cli-tool
        assert_eq!(graph.node_count(), 4);

        // Verify all packages were found
        let mut packages_found = FxHashSet::<Str>::default();
        for node in graph.node_weights() {
            packages_found.insert(node.package_json.name.clone());
        }
        assert!(packages_found.contains("yarn-monorepo"));
        assert!(packages_found.contains("core"));
        assert!(packages_found.contains("utils"));
        assert!(packages_found.contains("cli-tool"));

        // Verify dependency edges and their types
        let mut found_utils_peer_core = false;
        let mut found_cli_dep_core = false;
        let mut found_cli_dev_utils = false;

        for edge_ref in graph.edge_references() {
            let source = &graph[edge_ref.source()];
            let target = &graph[edge_ref.target()];

            if source.package_json.name == "utils" && target.package_json.name == "core" {
                assert_eq!(*edge_ref.weight(), DependencyType::Peer);
                found_utils_peer_core = true;
            }
            if source.package_json.name == "cli-tool" && target.package_json.name == "core" {
                assert_eq!(*edge_ref.weight(), DependencyType::Normal);
                found_cli_dep_core = true;
            }
            if source.package_json.name == "cli-tool" && target.package_json.name == "utils" {
                assert_eq!(*edge_ref.weight(), DependencyType::Dev);
                found_cli_dev_utils = true;
            }
        }

        assert!(found_utils_peer_core, "Utils should have peer dependency on core");
        assert!(found_cli_dep_core, "CLI should depend on core");
        assert!(found_cli_dev_utils, "CLI should have dev dependency on utils");
    }

    #[test]
    fn test_get_package_graph_mixed_workspace_protocols() {
        let temp_dir = TempDir::new().unwrap();
        let temp_dir_path = AbsolutePath::new(temp_dir.path()).unwrap();

        // Create package.json with workspaces (npm/yarn style)
        let root_package = serde_json::json!({
            "name": "mixed-protocols",
            "private": true,
            "workspaces": ["libs/*", "services/*"]
        });
        fs::write(temp_dir_path.join("package.json"), root_package.to_string()).unwrap();

        // Create directory structure
        fs::create_dir_all(temp_dir_path.join("libs")).unwrap();
        fs::create_dir_all(temp_dir_path.join("services")).unwrap();

        // Create a library with specific version
        fs::create_dir_all(temp_dir_path.join("libs/database")).unwrap();
        let db_pkg = serde_json::json!({
            "name": "@company/database",
            "version": "3.2.1"
        });
        fs::write(temp_dir_path.join("libs/database/package.json"), db_pkg.to_string()).unwrap();

        fs::create_dir_all(temp_dir_path.join("libs/codegen")).unwrap();
        let codegen_pkg = serde_json::json!({
            "name": "@company/codegen",
            "version": "0.0.0-dev"
        });
        fs::write(temp_dir_path.join("libs/codegen/package.json"), codegen_pkg.to_string())
            .unwrap();

        // Create service with various workspace protocol formats
        fs::create_dir_all(temp_dir_path.join("services/api")).unwrap();
        let api_pkg = serde_json::json!({
            "name": "api-service",
            "dependencies": {
                // Different workspace protocol formats
                "@company/database": "workspace:*",
                "external-lib": "^1.0.0"  // External dependency (not workspace)
            }
        });
        fs::write(temp_dir_path.join("services/api/package.json"), api_pkg.to_string()).unwrap();

        fs::create_dir_all(temp_dir_path.join("services/worker")).unwrap();
        let worker_pkg = serde_json::json!({
            "name": "worker-service",
            "dependencies": {
                "@company/database": "^3.0.0"
            },
            "devDependencies": {
                "@company/codegen": " * "
            }
        });
        fs::write(temp_dir_path.join("services/worker/package.json"), worker_pkg.to_string())
            .unwrap();

        fs::create_dir_all(temp_dir_path.join("services/legacy")).unwrap();
        let legacy_pkg = serde_json::json!({
            "name": "legacy-service",
            "dependencies": {
                "@company/database": "^2.0.0",
                "@company/codegen": "^0.0.0"
            }
        });
        fs::write(temp_dir_path.join("services/legacy/package.json"), legacy_pkg.to_string())
            .unwrap();

        let graph = discover_package_graph(temp_dir_path).unwrap();

        assert_eq!(graph.node_count(), 6);

        let mut edges: Vec<_> = graph
            .edge_references()
            .map(|edge_ref| {
                (
                    graph[edge_ref.source()].package_json.name.as_str(),
                    graph[edge_ref.target()].package_json.name.as_str(),
                    *edge_ref.weight(),
                )
            })
            .collect();
        edges.sort_unstable_by_key(|(source, target, _)| (*source, *target));
        assert_eq!(
            edges,
            [
                ("api-service", "@company/database", DependencyType::Normal),
                ("worker-service", "@company/codegen", DependencyType::Dev),
                ("worker-service", "@company/database", DependencyType::Normal),
            ]
        );
    }

    #[test]
    fn test_get_package_graph_npm_workspace_object_form() {
        let temp_dir = TempDir::new().unwrap();
        let temp_dir_path = AbsolutePath::new(temp_dir.path()).unwrap();

        // Create package.json with object-form workspaces (Bun/Yarn classic style)
        let root_package = serde_json::json!({
            "name": "bun-monorepo",
            "private": true,
            "workspaces": {
                "packages": ["packages/*", "apps/*"]
            }
        });
        fs::write(temp_dir_path.join("package.json"), root_package.to_string()).unwrap();

        // Create packages directory structure
        fs::create_dir_all(temp_dir_path.join("packages")).unwrap();
        fs::create_dir_all(temp_dir_path.join("apps")).unwrap();

        // Create shared library package
        fs::create_dir_all(temp_dir_path.join("packages/shared")).unwrap();
        let shared_pkg = serde_json::json!({
            "name": "@myorg/shared",
            "version": "1.0.0"
        });
        fs::write(temp_dir_path.join("packages/shared/package.json"), shared_pkg.to_string())
            .unwrap();

        // Create app that depends on shared
        fs::create_dir_all(temp_dir_path.join("apps/web")).unwrap();
        let web_app = serde_json::json!({
            "name": "web-app",
            "version": "0.1.0",
            "dependencies": {
                "@myorg/shared": "workspace:*"
            }
        });
        fs::write(temp_dir_path.join("apps/web/package.json"), web_app.to_string()).unwrap();

        let graph = discover_package_graph(temp_dir_path).unwrap();

        // Should have 3 nodes: root + shared + web-app
        assert_eq!(graph.node_count(), 3);

        // Verify packages were found
        let mut packages_found = FxHashSet::<Str>::default();
        for node in graph.node_weights() {
            packages_found.insert(node.package_json.name.clone());
        }
        assert!(packages_found.contains("bun-monorepo"));
        assert!(packages_found.contains("@myorg/shared"));
        assert!(packages_found.contains("web-app"));

        // Verify dependency edge
        let mut found_web_to_shared = false;
        for edge_ref in graph.edge_references() {
            let source = &graph[edge_ref.source()];
            let target = &graph[edge_ref.target()];
            if source.package_json.name == "web-app" && target.package_json.name == "@myorg/shared"
            {
                found_web_to_shared = true;
            }
        }
        assert!(found_web_to_shared, "Web app should depend on shared");
    }

    #[test]
    fn test_get_package_graph_bun_workspace_with_catalog() {
        let temp_dir = TempDir::new().unwrap();
        let temp_dir_path = AbsolutePath::new(temp_dir.path()).unwrap();

        // Create package.json with Bun catalog in object-form workspaces
        let root_package = serde_json::json!({
            "name": "bun-catalog-monorepo",
            "private": true,
            "workspaces": {
                "packages": ["packages/*"],
                "catalog": {
                    "react": "^19.0.0",
                    "vite": "npm:@voidzero-dev/vite-plus-core@latest"
                }
            }
        });
        fs::write(temp_dir_path.join("package.json"), root_package.to_string()).unwrap();

        // Create packages directory
        fs::create_dir_all(temp_dir_path.join("packages")).unwrap();

        // Create a package
        fs::create_dir_all(temp_dir_path.join("packages/app")).unwrap();
        let app_pkg = serde_json::json!({
            "name": "my-app",
            "dependencies": {
                "react": "catalog:"
            }
        });
        fs::write(temp_dir_path.join("packages/app/package.json"), app_pkg.to_string()).unwrap();

        let graph = discover_package_graph(temp_dir_path).unwrap();

        // Should have 2 nodes: root + app (catalog field is silently ignored)
        assert_eq!(graph.node_count(), 2);

        let mut packages_found = FxHashSet::<Str>::default();
        for node in graph.node_weights() {
            packages_found.insert(node.package_json.name.clone());
        }
        assert!(packages_found.contains("bun-catalog-monorepo"));
        assert!(packages_found.contains("my-app"));
    }
}
