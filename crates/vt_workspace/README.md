# vt_workspace

- Finds workspace roots (pnpm-workspace.yaml, package.json with workspaces field), loads all packages
- Builds a dependency graph with `workspace:` dependencies, and version ranges in npm, Yarn and Bun workspaces.
