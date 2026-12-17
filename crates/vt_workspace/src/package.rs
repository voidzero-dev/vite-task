use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};
use vt_path::RelativePathBuf;
use vt_str::Str;

#[derive(Copy, Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum DependencyType {
    Normal,
    Dev,
    Peer,
}

pub enum DependencyTarget {
    Name(Str),
    /// Relative to the package declaring the dependency.
    Path(RelativePathBuf),
}

#[derive(Serialize, Deserialize, Clone, Default)]
#[serde(rename_all = "camelCase")]
pub struct PackageJson {
    #[serde(default)]
    pub name: Str,
    #[serde(default)]
    pub scripts: FxHashMap<Str, Str>,
    #[serde(default)]
    pub dependencies: FxHashMap<Str, Str>,
    #[serde(default)]
    pub dev_dependencies: FxHashMap<Str, Str>,
    #[serde(default)]
    pub peer_dependencies: FxHashMap<Str, Str>,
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

impl PackageJson {
    pub fn get_workspace_dependencies(
        &self,
    ) -> impl Iterator<Item = (DependencyTarget, DependencyType)> + use<'_> {
        self.dependencies
            .iter()
            .map(|entry| (entry, DependencyType::Normal))
            .chain(self.dev_dependencies.iter().map(|entry| (entry, DependencyType::Dev)))
            .chain(self.peer_dependencies.iter().map(|entry| (entry, DependencyType::Peer)))
            .filter_map(|((key, value), dep_type)| {
                let Some(workspace_version) = value.strip_prefix("workspace:") else {
                    // TODO: support link-workspace-packages: https://pnpm.io/workspaces#workspace-protocol-workspace)
                    return None;
                };
                // A path can contain `@`, as in `workspace:../@team/lib`.
                let target = if workspace_version.starts_with("./")
                    || workspace_version.starts_with("../")
                {
                    DependencyTarget::Path(RelativePathBuf::new(workspace_version).ok()?)
                } else if let Some((name, _)) = workspace_version.rsplit_once('@') {
                    DependencyTarget::Name(name.into())
                } else {
                    DependencyTarget::Name(key.clone())
                };
                Some((target, dep_type))
            })
    }
}
