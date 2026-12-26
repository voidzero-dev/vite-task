# RFC: Fingerprint dependencies as a package graph

## Summary

When a task reads files from an installed package, `vp run` records which package it read, not each file. The packages a task read, and how it got to them, form a small graph that is stored with the cached run:

- a **node** for each package, identified by its folder, version and integrity;
- an **edge** for each link that leads to a package, such as `packages/api/node_modules/zod`.

A cached run is reused only if the same packages are still installed and still linked in the same way. Everything else a task reads is still fingerprinted file by file. [Exclusions](#exclusions) apply only to those files, so an update of a package the task used is never hidden.

The design has two layers:

1. **[The package graph](#layer-1-the-package-graph)** is the same for every package manager. It covers nodes, edges, exclusions, checking, miss reasons and the platform.
2. **[Package managers and layouts](#layer-2-package-managers-and-layouts)** holds only what differs between them.

This covers pnpm, npm, Yarn and Bun, with hoisted and non-hoisted layouts, including global stores and Yarn Plug'n'Play.

## Motivation

- **Stale hits.** Files in `node_modules/.bin` are fingerprinted only by whether they exist. When an update changes which version a package uses but the old version stays installed for another package, `vp run` can miss it. Vite's own commit [`928e721b3`](https://github.com/vitejs/vite/commit/928e721b3) moves TypeScript from 6.0.3 to 7.0.2. After it, `tsc -p src/node` in `packages/vite` is still a cache hit that replays the TypeScript 6 result. With pnpm's and Bun's global stores, packages are outside the workspace, where `vp run` ignores file accesses, so updating a transitive dependency is a stale hit too.
- **Too many files.** 41 tasks from five open-source repositories touched 101,166 paths in `node_modules`, which came from only 2,274 packages.
- **Unhelpful miss reasons.** `'node_modules/.pnpm/zod@4.6.5/node_modules/zod/index.js' removed` doesn't say that `zod` was updated.

## Example

`packages/api` and `packages/web` both use `zod`, and TypeScript is installed at the root:

```
acme/
├── package.json            devDependencies: typescript 6.0.3
├── packages/api/
│   ├── package.json        dependencies: zod 4.6.5
│   └── src/index.ts
└── packages/web/
    └── package.json        dependencies: zod 4.6.5
```

`vp run api#build` runs `tsc`. With pnpm, its fingerprint contains:

```
packages
  node_modules/.pnpm/typescript@6.0.3/node_modules/typescript    typescript 6.0.3  sha512-…
  node_modules/.pnpm/zod@4.6.5/node_modules/zod                  zod 4.6.5         sha512-…

links
  node_modules/typescript          → node_modules/.pnpm/typescript@6.0.3/node_modules/typescript
  packages/api/node_modules/zod    → node_modules/.pnpm/zod@4.6.5/node_modules/zod

paths
  packages/api/src/index.ts        content hash
  packages/api/tsconfig.json       content hash
  …
```

With npm, both packages are plain folders at the root, and only `.bin` links to one of them. The failed lookup shows that `packages/api` has no `zod` of its own:

```
packages
  node_modules/typescript          typescript 6.0.3  sha512-…
  node_modules/zod                 zod 4.6.5         sha512-…

links
  node_modules/.bin/tsc            → node_modules/typescript

paths
  packages/api/src/index.ts        content hash
  packages/api/tsconfig.json       content hash
  packages/api/node_modules        not found
  …
```

Now `packages/api` moves to `zod` 4.6.6, and `packages/web` stays on 4.6.5. Both versions are installed, so `zod` 4.6.5 is still there, unchanged. With pnpm, the link from `packages/api` now leads to 4.6.6. With npm, the lookup of `packages/api/node_modules` no longer fails, because 4.6.6 is installed there. The task runs again:

```
~/packages/api$ tsc ○ cache miss: 'zod' changed from 4.6.5 to 4.6.6, executing
```

If only `packages/web` had moved, `packages/api` would still get the same `zod`, and `api#build` would hit.

## Layer 1: the package graph

This layer gets three things from [layer 2](#layer-2-package-managers-and-layouts):

- which **package folder** a path belongs to;
- which **links** lead to it;
- the **[install state](#install-state)**: what the package manager recorded about the packages it installed. If it records nothing, its lockfile is used instead, and assumed to be in sync with what is installed.

### Sorting paths into packages and files

The tracked paths go through three steps, in this order:

1. **Find the packages.** Every path is followed through the links on its way, and the links are recorded as [edges](#edges). This includes paths outside the workspace, such as those in a global store or in Yarn's zip cache. All paths are still absolute here, because only then can a path in a store be matched with the link that leads to it.
2. **Drop what is outside.** A path outside the workspace is dropped, as today, unless it belongs to a package that the workspace's install leads to. The paths that are left are made relative, so that they are the same on every machine.
3. **Apply the [exclusions](#exclusions)** to the files.

Where a path ends decides how it is recorded, and whether it can be excluded:

| The path ends in                                                                                                                          | Recorded as                       | Can be excluded |
| ----------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------- | --------------- |
| An installed package                                                                                                                      | The package                       | No              |
| An installed package whose files can change without a new version (see below)                                                             | The package, and the file         | No              |
| A package that the install state doesn't list, or a local folder that was copied into `node_modules` or linked from outside the workspace | The file                          | No              |
| A `node_modules` folder itself, a script in `.bin`, or a package that isn't there                                                         | The listing, or whether it exists | No              |
| Anything else, such as source files, workspace packages and `node_modules/.vite`                                                          | The file, as today                | Yes             |

- **A path belongs to the innermost package that the install state lists.** Dependencies that a package bundles are therefore part of that package. If none is listed, the path belongs to the innermost package, which is then recorded as files. Without any install state or lockfile, that applies to every package.
- **A folder without a `package.json` isn't a package**, and its files are ordinary files. An example is `node_modules/$app`, which SvelteKit generates.
- **Failed lookups in `node_modules` matter**, also inside an installed package. If `node_modules/vite/node_modules` wasn't found, `vite` had no copies of its own. An update can add one without changing `vite`.
- **Names that start with a dot don't count** in the listing of a `node_modules` folder, and a folder with nothing else in it counts as not found. Otherwise, a new `node_modules/.vite` would look like a change of the installed packages.
- **A file in a package that the task also wrote** is recorded as a file, and can be excluded.

**Files that can change without a new version.** Install scripts and `patch-package` can change a package after it was unpacked, and the install state doesn't show it. So the files the task read are recorded too if the package:

- has an install script (`preinstall`, `install` or `postinstall`) or a `binding.gyp`;
- has a `patch-package` patch in `patches/`, for any version, because a patch for another version is still applied.

### Nodes

- **Each package from the step above.** Its identity is:
  - its folder;
  - its name and version, from its own `package.json`;
  - what the install state says about that name and version: the integrity, or the resolution (such as a Git commit) if there is none, and the patch. If several entries fit, such as a registry version and a fork with the same version, all of them count;
  - whether its files can change without a new version.
- **The workspace root, and every workspace package the task touched.** A workspace package is touched if the task accessed any path in it, including paths in its `node_modules`, and whether or not the path is excluded. These nodes have no identity of their own, because their files are recorded as files. They are where links start.

### Edges

An edge is a link and the place it leads to. Two kinds are recorded:

- **every link the task followed**, wherever it leads, including links in `.bin`;
- **every link to a node in the `node_modules` of the workspace root or a touched workspace package**, even if the task didn't follow it, because some tools start a package without going through its link. This covers `node_modules/<name>` and `node_modules/@scope/<name>`, but not `.bin`.

Other links aren't recorded. Otherwise every install would change the graph.

### Exclusions

Exclusions in `cache.input`, and paths that a tool reports with `ignoreInput`, apply to files, not to installed packages. These are always tracked:

- packages and links;
- failed lookups and listings of `node_modules`;
- every file that is [recorded for a package](#sorting-paths-into-packages-and-files), for example because an install script can change it.

Source files, build output and caches can still be excluded or ignored:

| Exclusion                                                   | Installed packages                               | Files                                                                  |
| ----------------------------------------------------------- | ------------------------------------------------ | ---------------------------------------------------------------------- |
| `"!node_modules/**"` in a workspace package                 | Tracked                                          | Leaves out caches in that `node_modules`, such as `node_modules/.vite` |
| `{ "pattern": "!**/node_modules/**", "base": "workspace" }` | Tracked                                          | Leaves out caches in every `node_modules`                              |
| `{ "pattern": "!**/dist/**", "base": "workspace" }`         | Tracked, also if the task read only `dist` files | Leaves out the `dist` folders of workspace packages                    |
| `ignoreInput("node_modules/.vite")`, called by a tool       | Tracked                                          | Leaves out that folder                                                 |

An exclusion is compared with the path that is recorded, after links are followed. If a task reads `packages/api/node_modules/lib/src/index.ts`, and `lib` is a workspace package, the recorded path is `packages/lib/src/index.ts`. That is a source file, so `!**/node_modules/**` doesn't leave it out. Paths reported with `ignoreInput` are followed in the same way first.

**This changes what existing exclusions do.** Today, `!**/node_modules/**` makes a task ignore dependency updates, and `!node_modules/**` makes it ignore those in the package's own `node_modules`. Paths reported with `ignoreInput` work the same way. None of them will do that any more: if a package that the task used is updated, the task runs again. A task that should ignore updates can turn automatic tracking off, by listing its inputs without `{ "auto": true }`, such as `"input": ["src/**"]`.

[`docs/inputs.md`](../inputs.md#auto-inference-with-exclusions) recommends `!node_modules/**` to keep files in `node_modules` from invalidating the cache. It has to be updated when this is implemented. Many projects already use this exclusion: a GitHub code search found it next to `{ auto: true }` in more than 100 `vite.config.ts` files, in about 40 repositories. Their tasks can then run again after updates that they ignore today.

**Nothing changes for the tools that call `ignoreInput` today.** None of them reports a path inside an installed package:

| Caller                                          | Paths it reports                                                                                                                                                               | What changes |
| ----------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | ------------ |
| Vite                                            | Its temporary config in `node_modules/.vite-temp`, its dependency cache in `node_modules/.vite` (or `cacheDir`), the build's `outDir`, and pnpm's `node_modules/.modules.yaml` | Nothing      |
| Vite+                                           | Its config snapshot in `node_modules/.vite-temp`, and Vitest's caches in `node_modules/.vite` and `node_modules/.vitest-cache`                                                 | Nothing      |
| The example in `@voidzero-dev/vite-task-client` | `node_modules/.cache/my-tool`                                                                                                                                                  | Nothing      |

These are all the callers of the client that a GitHub code search found, except for forks and an Astro integration that reports `.astro/**`. For Vite 8.4.6 and Vite+ 1.12.0, the calls were also recorded while building, testing and optimizing dependencies. Only a tool that reports a whole `node_modules` folder, or a folder of an installed package, would see a difference: updates of the packages in it are no longer hidden.

### Checking a cached run

A cached run is valid if all of these hold:

1. Every recorded package is still in the same place with the same identity.
2. Every recorded link still leads to the same place.
3. Every recorded path has the same fingerprint, as today.

Each check in 1 and 2 is one lookup. Nothing walks a dependency tree.

Packages and links that exist now but weren't recorded don't matter. If the task had looked for one, it would be in the graph, or in the failed lookups.

Folders, versions and links are always read from the installed packages, so a changed lockfile never makes a package look updated before it is installed. If the lockfile stands in for the install state, and no longer lists the installed version after a `git pull`, the task runs again.

### Miss reasons

A changed package or link is reported by name, once, rather than as a list of files:

| Change                                                        | Reason                                   |
| ------------------------------------------------------------- | ---------------------------------------- |
| Different version                                             | `'zod' changed from 4.6.5 to 4.6.6`      |
| Same version, but different peers, patch, build or Git commit | `'vite' changed, still at version 8.3.5` |
| The package is gone, or no longer available where it was used | `'zod' removed`                          |
| A lookup of a package failed, and now finds it                | `'zod' added`                            |

If a failed lookup now finds a `node_modules` folder with another copy of a recorded package, as in the npm [example](#example), the reason is the change of version. If it finds anything else, the reason is the path, as today: `'node_modules' added in 'packages/api'`.

The [run plan](./dry-run.md) gets a new kind of change, and `-vv` lists unchanged packages next to unchanged files:

```json
{
  "kind": "package",
  "name": "zod",
  "change": "changed",
  "from": "4.6.5",
  "to": "4.6.6",
  "dependent": "packages/api"
}
```

`change` is `added`, `removed` or `changed`, as for files. `from` and `to` are the same if only the content changed.

### The platform is in the cache key

A task can give a different result on another platform even if it read the same packages, and nothing in the graph would show it. So the cache key has the OS, the architecture and, on Linux, the libc (glibc or musl). The remote cache's keys already have the first two. Changes:

- **libc is added.** A task that reads no libc-specific package has the same graph on glibc and musl. It must be the libc of the machine, not the one `vp` was built for.
- **The local cache's keys get the same platform.** A `node_modules` folder can be shared by two platforms, for example by macOS and a Linux container.

The platform is also part of the key that finds a task's previous run to explain a miss. The first run on another platform is therefore reported as a first run, not as a change.

## Layer 2: package managers and layouts

Every layout with a `node_modules` folder is made of the same two things: real package folders, and links to them. One set of rules finds both in all of these layouts. What differs is:

- [where the packages are](#node_modules-layouts), and who links to them;
- [global stores](#global-stores), where packages are outside the workspace;
- [Yarn Plug'n'Play](#yarn-plugnplay), which has no `node_modules`;
- [the install state](#install-state): which file has it, and in which format.

### `node_modules` layouts

- **A package** is a real folder at `node_modules/<name>` or `node_modules/@scope/<name>` that has a `package.json`. In `node_modules/a/node_modules/b/index.js`, the package is `b`. Names that start with a dot, such as `.bin`, `.vite` and `.prisma`, are never packages.
- **A link** is a symlink inside `node_modules`, or a junction on Windows. Links inside a package's own folder don't count.
- **The one exception** is Yarn's `pnpm` linker. Its package folders are called `package`, so `node_modules/.store/<entry>/package` counts as a package folder too.

| Package manager | Layout               | Where `zod` is                                          | Who links to it                    |
| --------------- | -------------------- | ------------------------------------------------------- | ---------------------------------- |
| pnpm            | `isolated` (default) | `node_modules/.pnpm/zod@4.6.5/node_modules/zod`         | Workspace packages, other packages |
| pnpm            | `hoisted`            | `node_modules/zod`                                      | Only `.bin`                        |
| npm             | `hoisted` (default)  | `node_modules/zod`                                      | Only `.bin`                        |
| npm             | `linked`             | `node_modules/.store/zod@4.6.5-<hash>/node_modules/zod` | Workspace packages, other packages |
| Yarn 1          |                      | `node_modules/zod`                                      | Only `.bin`                        |
| Yarn 4          | `node-modules`       | `node_modules/zod`                                      | Only `.bin`                        |
| Yarn 4          | `pnpm`               | `node_modules/.store/zod-npm-4.6.5-<hash>/package`      | Workspace packages, other packages |
| Bun             | `hoisted`            | `node_modules/zod`                                      | Only `.bin`                        |
| Bun             | `isolated`           | `node_modules/.bun/zod@4.6.5/node_modules/zod`          | Workspace packages, other packages |

**In hoisted layouts**, installed packages aren't linked to each other. Which copy a package gets depends only on where the copies are. If there are several versions, the others are in the `node_modules` of whoever needs them, such as `packages/api/node_modules/zod`. The folders in the nodes and the failed lookups already record that.

**In non-hoisted layouts**, some tools start without going through a link: pnpm 12's scripts in `.bin` lead directly to a folder in `.pnpm`. The second kind of [edge](#edges) covers them.

### Global stores

pnpm's global virtual store (`enableGlobalVirtualStore`) and Bun's global store (`globalStore`) keep packages outside the workspace, in the store's `links` folder. Workspace packages link into it:

```
packages/api/node_modules/vite → <store>/links/@/vite/8.3.5/<hash>/node_modules/vite     pnpm
packages/api/node_modules/vite → node_modules/.bun/… → <cache>/links/vite@8.3.5-<hash>/node_modules/vite     Bun
```

- **A path in the store is kept if a link in the workspace leads to its package.** Each package version has its own folder in `links`, called an entry, with a hash in its name. The package is found while the path is still absolute. Then it is stored as if its entry were at `node_modules/.global/<entry>`, which is the same on every machine. Everything else in the store is dropped.
- **An entry's dependencies don't need to be recorded separately.** If anything that an entry depends on changes, its hash changes too. With pnpm, the hash also covers patches and builds. Bun keeps patched packages, and packages with an allowed install script, in the workspace instead.
- **A local folder that was copied into the store** is recorded as files, with paths that start at the link to it. A folder outside the workspace that is linked with `link:../../other/lib` is recorded in the same way.

As for all packages, [exclusions](#exclusions) don't apply to any of this.

### Yarn Plug'n'Play

There is no `node_modules`. `.pnp.cjs` has a table with every package, the zip file or folder it is in, and its dependencies. The table takes the place of folders and links:

- **A package** is a table entry. A path in a zip file or in `.yarn/unplugged` belongs to every entry with that location, because entries that differ only in peers share one. Zip files are often in a global cache outside the workspace, so paths are looked up in the table while they are still absolute. A path outside the workspace that isn't in the table is dropped.
- **A package's identity** is its reference, such as `npm:4.6.5` or `patch:…&hash=dd6896`, and the name of its zip file or folder. If the reference is only a URL, the zip file is hashed as well. A folder linked with `link:` or `portal:` is recorded as files.
- **The links** are the dependency lists of all nodes: recorded entries, touched workspace packages and the workspace root. A list is recorded as a whole, because a failed import touches no file, so there is no failed lookup to record. An import that isn't in an installed package's own list can still find the package in the root's list.
- **[Exclusions](#exclusions)** apply to none of these. A pattern such as `!.yarn/**` doesn't hide an update.
- **`.pnp.cjs` itself** is fingerprinted as a file, without the table, so it can be excluded. Yarn can also put the table in `.pnp.data.json`.

### Install state

This is what the package manager wrote in `node_modules`, or the lockfile where it writes nothing usable there. The lockfile is then assumed to be in sync with what is installed.

Packages are looked up by name and version. In `.yarn-state.yml` they are looked up by folder, because its entries don't always have a version.

| Package manager | Layout         | Source                            | Notes                                                                                                                                   |
| --------------- | -------------- | --------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------- |
| pnpm            | All            | `node_modules/.pnpm/lock.yaml`    |                                                                                                                                         |
| npm             | `hoisted`      | `node_modules/.package-lock.json` |                                                                                                                                         |
| npm             | `linked`       | `package-lock.json`               | `node_modules/.package-lock.json` exists, but some installs leave out the integrity                                                     |
| Yarn 1          |                | `yarn.lock`                       | `node_modules/.yarn-integrity` exists, but doesn't list versions                                                                        |
| Yarn 4          | `node-modules` | `node_modules/.yarn-state.yml`    | Has no integrity, but an entry's name has the version, Git commit or patch hash. If it has only a URL, the package is recorded as files |
| Yarn 4          | `pnpm`         | `yarn.lock`                       |                                                                                                                                         |
| Yarn 4          | Plug'n'Play    | `.pnp.cjs`                        | [See above](#yarn-plugnplay)                                                                                                            |
| Bun             | All            | `bun.lock`                        | Names patch files without a hash, so the hash of the patch file is added                                                                |

**When a task reads the install state itself.** Almost any update changes these files, and Vite reads them to decide whether to optimize dependencies again. All seven Vitest tasks recorded for the history below did too. They are therefore fingerprinted only by whether they exist, as pnpm's `.modules.yaml` already is:

- `node_modules/.pnpm/lock.yaml`
- `node_modules/.package-lock.json`
- `node_modules/.yarn-state.yml` and `node_modules/.yarn-integrity`
- `.yarn/install-state.gz`

This is safe for commands that list the installed packages, because they also read the lockfile at the root. Lockfiles are still fingerprinted by content. The exception is [`npm ls`](#limitations).

## Evidence

A Python prototype of these rules was tested on Linux.

**Dependency changes.** Each of 32 changes was made in small workspaces, with 24 combinations of package manager version and layout: pnpm 10 to 12, npm 10 to 12, Yarn 1 and 4, and Bun 1.4 and 1.5. Combinations that don't support a change were left out. After each install, the task ran again to see whether its output really changed. A _stale hit_ is a hit although the output changed. A _needless miss_ is a miss although it didn't.

| Change                                                                                                       | Runs | Output changed | Stale hits today | Stale hits with the graph | Needless misses today | Needless misses with the graph |
| ------------------------------------------------------------------------------------------------------------ | ---: | -------------: | ---------------: | ------------------------: | --------------------: | -----------------------------: |
| Another version or folder: direct, transitive, peer, undeclared, bundled or linked dependencies, and aliases |  300 |            280 |                3 |                         0 |                     5 |                              3 |
| A tool in `.bin`                                                                                             |   69 |             66 |               33 |                         0 |                     0 |                              0 |
| Same version, other content: patch, Git commit, tarball, build script, or a local folder                     |  280 |            271 |                8 |                         0 |                     3 |                              3 |
| Nothing the task uses                                                                                        |   96 |              0 |                0 |                         0 |                    22 |                              0 |
| **Total**                                                                                                    |  745 |            617 |               44 |                         0 |                    30 |                              6 |

Five of the six needless misses come from the task's own `package.json`, which the change edited.

**Exclusions and ignored paths.** The same runs were repeated with `node_modules` excluded in `cache.input`, and with `node_modules` reported by the task with `ignoreInput`. Both gave the same numbers, so each row stands for both:

| `node_modules` is excluded or ignored | Stale hits today | Stale hits if [exclusions came first](#alternatives) | Stale hits with the graph | Needless misses with the graph |
| ------------------------------------- | ---------------: | ---------------------------------------------------: | ------------------------: | -----------------------------: |
| Nowhere                               |               44 |                                                    0 |                         0 |                              6 |
| In the task's package                 |              109 |                                                   55 |                         0 |                              6 |
| In the whole workspace                |              334 |                                                  339 |                         0 |                              6 |

- **The recorded graph doesn't depend on exclusions.** 54 tasks recorded in the seven repositories below had exactly the same graph with each of these settings, and also with the paths that Vite and Vite+ report. The results below therefore hold with exclusions too. If exclusions came first, `!**/node_modules/**` would leave none of the 3,192 packages in these graphs.
- **Exclusions still work for files.** In six layouts, edits to excluded source files, build output, `node_modules/.vite`, `node_modules/.cache` and `node_modules/$app` were all hits. The one miss was a `node_modules/$app` that didn't exist before ([why](#limitations)).

**Real history.** Tasks were recorded in open-source repositories. The rules were then applied to every change in the history of the lockfile, without installing each one:

| Repositories                             | Tasks × lockfile changes | Packages the task read changed | Missed by the graph | Needless misses with the graph | Needless misses when hashing the whole lockfile |
| ---------------------------------------- | -----------------------: | -----------------------------: | ------------------: | -----------------------------: | ----------------------------------------------: |
| vite, vitest, astro, void, t3code (pnpm) |                    7,545 |                          1,298 |                   0 |            208 of 6,247 (3.3%) |                          6,167 of 6,247 (98.7%) |
| rollup, lerna (npm)                      |                    3,064 |                            784 |                   0 |             13 of 2,280 (0.6%) |                          2,156 of 2,280 (94.6%) |

- **Real tools.** `vite build`, `tsc` and `vitest run` were run in 12 of the layouts. Without a change, they always hit. After updating a package that only another workspace package uses, they hit in the 10 layouts where they can be started from `.bin`. Plug'n'Play and Yarn's `pnpm` linker have no `.bin`, and starting them with `yarn <tool>` made them miss ([why](#limitations)). Excluding `node_modules` changed none of this, and an update of a transitive dependency of Vite was still a miss for `vite build` and `vitest run`. The Vite commit from the motivation is now a miss.
- **Size.** The 101,166 paths in `node_modules` become 2,274 packages, 4,547 links and 27,763 paths, of which 26,210 are failed lookups.
- **Paths outside the workspace.** The same 41 tasks touched 9,967 of them. 2,068 were in some other `node_modules`, such as the one for global tools. The install led to none of them, so all were dropped.
- **Speed.** Checking the graph was 7 to 33 times faster than hashing every file, measured on four of the tasks with both checks in Python. Reading the install state comes on top. In a separate Rust test, the `packages` section of the five `lock.yaml` files (0.5 to 1.1 MB) took 8 to 16 ms, and npm's file 2 to 4 ms.
- **Other machines.** Workspaces in different directories, with different stores, give the same graph. The one exception is `file:` packages in [some layouts](#limitations).

## Limitations

**Changes that go unnoticed:**

- **Packages edited in place**, by hand or by a tool such as `ts-patch`. Their version stays the same. Use the package manager's patches or `patch-package` instead.
- **With Bun, a run between pulling a changed patch and installing it.** The run is recorded as if the patch were installed, because `bun.lock` stands in for the install state. After the install, that result is still a hit. This was the only stale hit found from assuming that the lockfile is in sync, and Bun's global store doesn't have it.
- **`npm ls`** reads the installed packages only from npm's install state file. A cached task that runs it should add `{ "pattern": "package-lock.json", "base": "workspace" }` to `cache.input`, next to `{ "auto": true }`.
- **Packages installed by another project.** If a link leads to a folder outside the workspace, the files in that folder are tracked, but not the packages that were installed for it there.
- **Two packages with the same command.** If both stay installed and `.bin` switches from one to the other, that is noticed only where `.bin` has links. On Windows, and in pnpm's `isolated` layout, it has scripts, which are fingerprinted by whether they exist, as today.

**Needless misses:**

- **Between a pull and the install, if the lockfile stands in for the install state.** A task that uses an updated package runs again right after the pull, and once more after the install.
- **Updates that a task should ignore.** No exclusion leaves out an installed package, so ignoring its updates means turning automatic tracking off for the whole task ([why](#exclusions)).
- **Dependencies the task doesn't read.** In non-hoisted layouts, a package's folder name includes its peers, so updating a peer is a miss even if the task never reads it. With npm's `linked` layout and global stores, the name covers all dependencies, so any update below a package the task uses is a miss.
- **Commands started through the package manager.** `yarn <tool>` reads `yarn.lock` and every workspace package's `package.json`, and `pnpm exec` and `pnpm run` read `pnpm-lock.yaml` in pnpm 12. These tasks run again after any dependency change, as today. It affects Plug'n'Play and Yarn's `pnpm` linker most, because they have no `.bin` folder to start tools from.
- **The first copy in a `node_modules` folder.** Many tools look for `packages/api/node_modules` before anything else. With a hoisted layout it may not exist, and then any package that an update puts there is a miss.
- **Generated folders with a package-like name.** Files in `node_modules/$app` can be excluded. But if a task looked for that folder before another tool created it, it looks like a new package, and the task runs again once. A name that starts with a dot avoids this.
- **Vite's lockfile check, with Bun or Yarn's `pnpm` linker.** There is no install state file, so Vite reads `bun.lock` or `yarn.lock` instead, and some Vitest runs do too. Excluding it is safe, because the packages themselves are tracked: `{ "pattern": "!bun.lock", "base": "workspace" }`.
- **`pnpm-workspace.yaml`.** `vp build`, `vp test` and `vp pack` read this file, so any catalog edit is still a miss for them. In the pnpm history above, it would add a miss in 975 of the 6,247 cases (16%) where the packages hadn't changed, all in the two repositories that use these commands. It needs its own fix.
- **Local `file:` packages in a remote cache.** pnpm's global store and npm's `linked` layout put the absolute path of a `file:` package or tarball into its folder name. Machines with the workspace at different paths don't share results of tasks that read one.

**Not covered:** pnpm with `nodeLinker: pnp`, a `virtualStoreDir` outside the workspace, and Bun's old binary lockfile, `bun.lockb`. These keep today's behavior.

## Implementation

1. **Resolve paths to packages** in a new module that takes the absolute paths from fspy. It can't start from the reads that `observe_fspy` returns, as those have already been filtered by the exclusions and `ignoreInput`. It can't start from `TrackedPathAccesses` either, which has already dropped everything outside the workspace. The module follows links in `node_modules`, finds the package folder, and splits the reads into the graph and the files. Many paths share a few folders, so each link is read once. Link targets are made relative to the workspace too, because junctions on Windows have absolute ones.
2. **Drop and filter afterwards.** `TrackedPathAccesses` then drops the paths outside the workspace that belong to no recorded package, and makes the rest relative. `observe_fspy` applies the exclusions and `ignoreInput` to the files only. The same goes for the entries of a listed folder, which `PostRunFingerprint::create` filters today: in a `node_modules` folder, no package is left out.
3. **Read the install state** at most once per `vp run`, and again only when the file changes. Each source in the [table](#install-state) needs a small parser that returns the same thing: for a name and version, what was installed. If the file changes while a task runs, that task is recorded file by file.
4. **Record the graph** in `PostRunFingerprint` next to `inferred_inputs`. It belongs in the cache value, not the key, because it is known only after a run.
5. **Check the graph** before the paths. It is cheaper, and gives a better miss reason.
6. **Use one platform header for all cache keys.** The remote cache's `KeyHeader` gets the libc, and the local cache puts the same header in front of both of its keys (`CacheEntryKey` and `ExecutionCacheKey`).

Steps 1 to 6 ship together for all `node_modules` layouts. The cache schema version goes up, so existing cached runs are not reused.

Plug'n'Play is separate code and can follow later. Until then it keeps today's behavior, which is correct but coarse: `.pnp.cjs` is fingerprinted as a whole, so any dependency change is a miss.

Before release:

- **Test on Windows and macOS.** All results above are from Linux. Windows has junctions instead of symlinks, and scripts instead of links in `.bin`.
- **Check that hits don't get slower**, including the time to read the install state. pnpm's file needs a parser that skips everything but `packages` and `patchedDependencies`.
- **Update [`docs/inputs.md`](../inputs.md)** and the changelog, because [existing exclusions](#exclusions) of `node_modules` no longer hide dependency updates.
- **Cover the dependency changes above** with end-to-end tests, for at least one version of each package manager and layout.

## Alternatives

- **Don't read the install state at all**, and identify a package by the hash of its own `package.json`. That needs no parsers and no assumption about lockfiles. But a patch, a Git commit or a replaced tarball doesn't change `package.json`, so those packages have to be found through each package manager's settings for overrides, catalogs and patches, and recorded as files. An earlier prototype of this had no stale hits either, but it was tested with only 23 of the changes above.
- **Take links from the install state too**, as declared dependencies. For non-hoisted layouts this gives the same graph as the links on disk. But it needs a different lookup for each package manager, and doesn't show which version an undeclared import gets.
- **Hash the whole lockfile.** Simple and safe, but almost any dependency update reruns every task, as the 98.7% above shows.
- **Apply exclusions first, and find the packages in what is left.** That is one filter for everything, as today, and `!**/node_modules/**` would still make a task ignore dependency updates. But what an exclusion hides would then depend on the layout: `!node_modules/**` in a package hides a dependency that npm installed in that folder, but not one that pnpm installed in `.pnpm`. In the [runs above](#evidence), it left 55 stale hits, and 339 if the whole workspace's `node_modules` was excluded.
- **Record packages without links.** This misses changes when both versions stay installed, as in the [example](#example).
- **Ignore changes in dependencies a task didn't read.** Walking both dependency trees from the workspace packages, instead of comparing folders, cuts needless misses for pnpm from 3.3% to 0.4%. It can be added later.
- **Leave out failed lookups of other platforms' packages**, such as esbuild's search for `@esbuild/darwin-arm64` on Linux. This would matter only for sharing results between platforms, which the cache key rules out.
