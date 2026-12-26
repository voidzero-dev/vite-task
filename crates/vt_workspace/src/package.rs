use js_semver::{Range, Version};
use rustc_hash::FxHashMap;
use serde::{Deserialize, Deserializer, Serialize};
use vt_str::Str;

use crate::WorkspaceCatalogs;

#[derive(Copy, Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum DependencyType {
    Normal,
    Dev,
    Peer,
}

#[derive(Serialize, Deserialize, Clone, Default)]
#[serde(rename_all = "camelCase")]
pub struct PackageJson {
    #[serde(default)]
    pub name: Str,
    #[serde(default, deserialize_with = "string_or_empty")]
    pub version: Str,
    #[serde(default)]
    pub scripts: FxHashMap<Str, Str>,
    #[serde(default)]
    pub dependencies: FxHashMap<Str, Str>,
    #[serde(default)]
    pub dev_dependencies: FxHashMap<Str, Str>,
    #[serde(default)]
    pub peer_dependencies: FxHashMap<Str, Str>,
}

/// Package managers accept a `version` that isn't a string, so it must not fail the whole workspace.
fn string_or_empty<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Str, D::Error> {
    Ok(match serde_json::Value::deserialize(deserializer)? {
        serde_json::Value::String(value) => value.into(),
        _ => Str::default(),
    })
}

impl std::fmt::Debug for PackageJson {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if std::env::var("VITE_DEBUG_VERBOSE").is_ok_and(|v| v != "0" && v != "false") {
            write!(
                f,
                "PackageJson {{ name: {:?}, scripts: {:?}, dependencies: {:?}, dev_dependencies: {:?}, peer_dependencies: {:?} }}",
                self.name,
                self.scripts,
                self.dependencies,
                self.dev_dependencies,
                self.peer_dependencies
            )
        } else {
            write!(f, "PackageJson {{ name: {:?}, scripts: {:?} }}", self.name, self.scripts)
        }
    }
}

/// A dependency in a `package.json` that can resolve to a workspace package.
pub(crate) struct WorkspaceDependency {
    /// The name of the package depended on. It differs from the key in `package.json` for an alias like
    /// `"alias": "workspace:name@*"`.
    pub name: Str,
    /// The `package.json` field that lists the dependency.
    pub dep_type: DependencyType,
    /// The version range that the workspace package must satisfy, or `None` for a `workspace:` dependency, which
    /// links whatever the version.
    pub range: Option<Str>,
}

impl PackageJson {
    /// Returns the dependencies that can resolve to a workspace package.
    ///
    /// `link_workspace_packages` also returns dependencies that aren't `workspace:`, for package managers that link a
    /// workspace package whenever its version satisfies the range, as npm, Yarn and Bun do.
    pub(crate) fn get_workspace_dependencies<'a>(
        &'a self,
        catalogs: &'a WorkspaceCatalogs,
        link_workspace_packages: bool,
    ) -> impl Iterator<Item = WorkspaceDependency> + use<'a> {
        self.dependencies
            .iter()
            .map(|entry| (entry, DependencyType::Normal))
            .chain(self.dev_dependencies.iter().map(|entry| (entry, DependencyType::Dev)))
            .chain(self.peer_dependencies.iter().map(|entry| (entry, DependencyType::Peer)))
            .filter_map(move |((key, value), dep_type)| {
                let Some(workspace_version) = value
                    .strip_prefix("workspace:")
                    .or_else(|| catalogs.resolve(key, value)?.strip_prefix("workspace:"))
                else {
                    return link_workspace_packages.then(|| WorkspaceDependency {
                        name: key.clone(),
                        dep_type,
                        range: Some(value.clone()),
                    });
                };
                // TODO: support paths: https://github.com/pnpm/pnpm/pull/2972
                Some(WorkspaceDependency {
                    name: if let Some((name, _)) = workspace_version.rsplit_once('@') {
                        name.into()
                    } else {
                        key.clone()
                    },
                    dep_type,
                    range: None,
                })
            })
    }
}

/// `*` and an empty range match any version, prereleases included, as npm does.
///
/// <https://github.com/npm/cli/blob/latest/workspaces/arborist/lib/dep-valid.js>
pub(crate) fn version_satisfies(version: &str, range: &str) -> bool {
    let range = range.trim();
    range.is_empty()
        || range == "*"
        || Version::parse(version)
            .is_ok_and(|version| Range::parse(range).is_ok_and(|range| range.satisfies(&version)))
}
