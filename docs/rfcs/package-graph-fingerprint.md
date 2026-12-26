# RFC: Fingerprint dependencies as a package graph

## Summary

When a task reads files from an installed package, `vp run` records which package it read, not each file. The packages a task read, and how it got to them, form a small graph that is stored with the cached run:

- a **node** for each package, identified by its folder, version and integrity;
- an **edge** for each link that leads to a package, such as `packages/api/node_modules/zod`.

A cached run is reused only if the same packages are still installed and still linked in the same way. Everything else a task reads is still fingerprinted file by file.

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

Every tracked path that is left after the [exclusions](#exclusions) is followed through the links on its way. The links are recorded as [edges](#edges). Where the path ends decides the rest:

| The path ends in                                                                                        | Recorded as                            |
| ------------------------------------------------------------------------------------------------------- | -------------------------------------- |
| An installed package                                                                                    | The package                            |
| An installed package whose files can change without a new version (see below)                           | The package, and the file              |
| A local folder, such as a workspace package or `file:../lib`, also if it was copied into `node_modules` | The file                               |
| A `node_modules` folder itself, or a package that isn't there                                           | The listing or failed lookup, as today |
| Anything else, such as source files and `node_modules/.vite`                                            | The file, as today                     |

- **Failed lookups in `node_modules` matter**, also inside an installed package. If `node_modules/vite/node_modules` wasn't found, `vite` had no copies of its own. An update can add one without changing `vite`.
- **A package that the install state doesn't list** is recorded as files. Without any install state or lockfile, that applies to every package.
- **A file in a package that the task also wrote** is recorded as a file.

**Files that can change without a new version.** Install scripts and `patch-package` can change a package after it was unpacked, and the install state doesn't show it. So the files the task read are recorded too if the package:

- has an install script (`preinstall`, `install` or `postinstall`) or a `binding.gyp`;
- has a `patch-package` patch in `patches/`, for any version, because a patch for another version is still applied.

### Nodes

- **Each package from the step above.** Its identity is:
  - its folder;
  - its name and version, from its own `package.json`;
  - what the install state says about that name and version: the integrity, or the resolution (such as a Git commit) if there is none, and the patch. If several entries fit, such as a registry version and a fork with the same version, all of them count;
  - whether its files can change without a new version.
- **The workspace root, and every workspace package the task touched.** A workspace package is touched if any path in it is left after the exclusions, including paths in its `node_modules`. These nodes have no identity of their own, because their files are recorded as files. They are where links start.

### Edges

An edge is a link and the place it leads to. Two kinds are recorded:

- **every link the task followed**, wherever it leads, including links in `.bin`;
- **every link to a node in the `node_modules` of the workspace root or a touched workspace package**, even if the task didn't follow it, because some tools start a package without going through its link. This covers `node_modules/<name>` and `node_modules/@scope/<name>`, but not `.bin`.

Other links aren't recorded. Otherwise every install would change the graph.

### Exclusions

Exclusions in `cache.input` come first. An excluded path is not an input, so it doesn't record a package either. This is the filter `vp run` already applies to the paths a task reads, including those a tool reports with `ignoreInput`. A package is left out only if every path the task accessed in it is excluded:

| Exclusion                                                   | Effect on dependencies                                                                                                                         |
| ----------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------- |
| `"!node_modules/**"` in a workspace package                 | Still tracked, because most packages are installed elsewhere. With hoisted layouts, copies in the package's own `node_modules` are not tracked |
| `{ "pattern": "!**/node_modules/**", "base": "workspace" }` | Not tracked, so updates are ignored, as today                                                                                                  |
| `{ "pattern": "!**/dist/**", "base": "workspace" }`         | Still tracked, unless the task accessed nothing but `dist` files in a package                                                                  |

The second kind of edge isn't filtered. It depends on which packages are recorded, not on a path the task accessed. That is how the first exclusion still notices when a link moves to another version.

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

- **Paths in `links` are kept**, although they are outside the workspace. Each package version has its own folder there, called an entry, with a hash in its name. A path is treated as if its entry were at `node_modules/.global/<entry>`. That makes paths the same on every machine, and an exclusion of `**/node_modules/**` covers them too.
- **Only packages that a link in the workspace leads to are recorded.** If anything that an entry depends on changes, its hash changes too, so its dependencies don't need to be recorded separately. With pnpm, the hash also covers patches and builds. Bun keeps patched packages, and packages with an allowed install script, in the workspace instead.
- **A local folder that was copied into the store** is recorded as files, like any other local folder, with paths that start at the link to it.

### Yarn Plug'n'Play

There is no `node_modules`. `.pnp.cjs` has a table with every package, the zip file or folder it is in, and its dependencies. The table takes the place of folders and links:

- **A package** is a table entry. A path in a zip file or in `.yarn/unplugged` belongs to every entry with that location, because entries that differ only in peers share one. Zip files are often in a global cache outside the workspace, so those paths are kept too.
- **A package's identity** is its reference, such as `npm:4.6.5` or `patch:…&hash=dd6896`, and the name of its zip file or folder. If the reference is only a URL, the zip file is hashed as well.
- **The links** are the dependency lists of all nodes: recorded entries, touched workspace packages and the workspace root. A list is recorded as a whole, because a failed import touches no file, so there is no failed lookup to record. An import that isn't in an installed package's own list can still find the package in the root's list.
- **`.pnp.cjs` itself** is fingerprinted without the table. Yarn can also put the table in `.pnp.data.json`.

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

**Dependency changes.** Each of 27 changes was made in small workspaces, with 24 combinations of package manager version and layout: pnpm 10 to 12, npm 10 to 12, Yarn 1 and 4, and Bun 1.4 and 1.5. Combinations that don't support a change were left out. After each install, the task ran again to see whether its output really changed. A _stale hit_ is a hit although the output changed. A _needless miss_ is a miss although it didn't.

| Change                                                                                              | Runs | Output changed | Stale hits today | Stale hits with the graph | Needless misses today | Needless misses with the graph |
| --------------------------------------------------------------------------------------------------- | ---: | -------------: | ---------------: | ------------------------: | --------------------: | -----------------------------: |
| Another version or folder: direct, transitive, peer, undeclared or linked dependencies, and aliases |  254 |            236 |                3 |                         0 |                     5 |                              3 |
| A tool in `.bin`                                                                                    |   69 |             66 |               33 |                         0 |                     0 |                              0 |
| Same version, other content: patch, Git commit, tarball, `file:` folder, build script               |  210 |            201 |                6 |                         0 |                     4 |                              4 |
| Nothing the task uses                                                                               |   96 |              0 |                0 |                         0 |                    22 |                              0 |
| **Total**                                                                                           |  629 |            503 |               42 |                         0 |                    31 |                              7 |

Five of the seven needless misses come from the task's own `package.json`, which the change edited.

**Real history.** Tasks were recorded in open-source repositories. The rules were then applied to every change in the history of the lockfile, without installing each one:

| Repositories                             | Tasks × lockfile changes | Packages the task read changed | Missed by the graph | Needless misses with the graph | Needless misses when hashing the whole lockfile |
| ---------------------------------------- | -----------------------: | -----------------------------: | ------------------: | -----------------------------: | ----------------------------------------------: |
| vite, vitest, astro, void, t3code (pnpm) |                    7,545 |                          1,298 |                   0 |            208 of 6,247 (3.3%) |                          6,167 of 6,247 (98.7%) |
| rollup, lerna (npm)                      |                    3,064 |                            784 |                   0 |             13 of 2,280 (0.6%) |                          2,156 of 2,280 (94.6%) |

- **Real tools.** `vite build`, `tsc` and `vitest run` were run in 12 of the layouts. Without a change, they always hit. After updating a package that only another workspace package uses, they hit in the 10 layouts where they can be started from `.bin`. Plug'n'Play and Yarn's `pnpm` linker have no `.bin`, and starting them with `yarn <tool>` made them miss ([why](#limitations)). The Vite commit from the motivation is now a miss.
- **Size.** The 101,166 paths in `node_modules` become 2,274 packages, 4,547 links and 33,282 paths, of which 31,644 are failed lookups.
- **Speed.** Checking the graph was 7 to 36 times faster than hashing every file, measured on four of the tasks with both checks in Python. Reading the install state comes on top. In a separate Rust test, the `packages` section of the five `lock.yaml` files (0.5 to 1.1 MB) took 8 to 16 ms, and npm's file 2 to 4 ms.
- **Other machines.** Workspaces in different directories, with different stores, give the same graph. The one exception is `file:` packages in [some layouts](#limitations).

## Limitations

**Changes that go unnoticed:**

- **Packages edited in place**, by hand or by a tool such as `ts-patch`. Their version stays the same. Use the package manager's patches or `patch-package` instead.
- **With Bun, a run between pulling a changed patch and installing it.** The run is recorded as if the patch were installed, because `bun.lock` stands in for the install state. After the install, that result is still a hit. This was the only stale hit found from assuming that the lockfile is in sync, and Bun's global store doesn't have it.
- **`npm ls`** reads the installed packages only from npm's install state file. A cached task that runs it should add `{ "pattern": "package-lock.json", "base": "workspace" }` to `cache.input`, next to `{ "auto": true }`.
- **Two packages with the same command.** If both stay installed and `.bin` switches from one to the other, that is noticed only where `.bin` has links. On Windows, and in pnpm's `isolated` layout, it has scripts, which are fingerprinted by whether they exist, as today.

**Needless misses:**

- **Between a pull and the install, if the lockfile stands in for the install state.** A task that uses an updated package runs again right after the pull, and once more after the install.
- **Dependencies the task doesn't read.** In non-hoisted layouts, a package's folder name includes its peers, so updating a peer is a miss even if the task never reads it. With npm's `linked` layout and global stores, the name covers all dependencies, so any update below a package the task uses is a miss.
- **Commands started through the package manager.** `yarn <tool>` reads `yarn.lock` and every workspace package's `package.json`, and `pnpm exec` and `pnpm run` read `pnpm-lock.yaml` in pnpm 12. These tasks run again after any dependency change, as today. It affects Plug'n'Play and Yarn's `pnpm` linker most, because they have no `.bin` folder to start tools from.
- **The first copy in a `node_modules` folder.** Many tools look for `packages/api/node_modules` before anything else. With a hoisted layout it may not exist, and then any package that an update puts there is a miss.
- **Vite's lockfile check, with Bun or Yarn's `pnpm` linker.** There is no install state file, so Vite reads `bun.lock` or `yarn.lock` instead, and some Vitest runs do too. Excluding it is safe, because the packages themselves are tracked: `{ "pattern": "!bun.lock", "base": "workspace" }`.
- **`pnpm-workspace.yaml`.** `vp build`, `vp test` and `vp pack` read this file, so any catalog edit is still a miss for them. In the pnpm history above, it would add a miss in 975 of the 6,247 cases (16%) where the packages hadn't changed, all in the two repositories that use these commands. It needs its own fix.
- **Local `file:` packages in a remote cache.** pnpm's global store and npm's `linked` layout put the absolute path of a `file:` package or tarball into its folder name. Machines with the workspace at different paths don't share results of tasks that read one.

**Not covered:** pnpm with `nodeLinker: pnp`, a `virtualStoreDir` outside the workspace, and Bun's old binary lockfile, `bun.lockb`. These keep today's behavior.

## Implementation

1. **Resolve paths to packages** in a new module next to `tracked_accesses`: follow links in `node_modules`, find the package folder, and store link targets relative to the workspace (junctions on Windows have absolute targets). Many paths share a few folders, so each link is read once. It starts from the reads that `observe_fspy` has already filtered.
2. **Keep some paths outside the workspace.** `TrackedPathAccesses` drops them all today. It has to keep those in a global store and, with Plug'n'Play, in the zip files listed in `.pnp.cjs`.
3. **Read the install state** at most once per `vp run`, and again only when the file changes. Each source in the [table](#install-state) needs a small parser that returns the same thing: for a name and version, what was installed. If the file changes while a task runs, that task is recorded file by file.
4. **Record the graph** in `PostRunFingerprint` next to `inferred_inputs`. It belongs in the cache value, not the key, because it is known only after a run.
5. **Check the graph** before the paths. It is cheaper, and gives a better miss reason.
6. **Use one platform header for all cache keys.** The remote cache's `KeyHeader` gets the libc, and the local cache puts the same header in front of both of its keys (`CacheEntryKey` and `ExecutionCacheKey`).

Steps 1 to 6 ship together for all `node_modules` layouts. The cache schema version goes up, so existing cached runs are not reused.

Plug'n'Play is separate code and can follow later. Until then it keeps today's behavior, which is correct but coarse: `.pnp.cjs` is fingerprinted as a whole, so any dependency change is a miss.

Before release:

- **Test on Windows and macOS.** All results above are from Linux. Windows has junctions instead of symlinks, and scripts instead of links in `.bin`.
- **Check that hits don't get slower**, including the time to read the install state. pnpm's file needs a parser that skips everything but `packages` and `patchedDependencies`.
- **Cover the dependency changes above** with end-to-end tests, for at least one version of each package manager and layout.

## Alternatives

- **Don't read the install state at all**, and identify a package by the hash of its own `package.json`. That needs no parsers and no assumption about lockfiles. But a patch, a Git commit or a replaced tarball doesn't change `package.json`, so those packages have to be found through each package manager's settings for overrides, catalogs and patches, and recorded as files. An earlier prototype of this had no stale hits either, in 23 of the 27 changes above.
- **Take links from the install state too**, as declared dependencies. For non-hoisted layouts this gives the same graph as the links on disk. But it needs a different lookup for each package manager, and doesn't show which version an undeclared import gets.
- **Hash the whole lockfile.** Simple and safe, but almost any dependency update reruns every task, as the 98.7% above shows.
- **Record packages before applying exclusions.** Dependency updates would then be noticed even if all of `node_modules` is excluded. But the same exclusion would mean different things for packages and files, and the unfiltered paths would have to be kept just for this.
- **Record packages without links.** This misses changes when both versions stay installed, as in the [example](#example).
- **Ignore changes in dependencies a task didn't read.** Walking both dependency trees from the workspace packages, instead of comparing folders, cuts needless misses for pnpm from 3.3% to 0.4%. It can be added later.
- **Leave out failed lookups of other platforms' packages**, such as esbuild's search for `@esbuild/darwin-arm64` on Linux. This would matter only for sharing results between platforms, which the cache key rules out.
