# RFC: Fingerprint dependencies as a package graph

## Summary

When a task reads files from an installed package, `vp run` records which package it read, not each file. The packages a task read, and how they depend on each other, form a small graph that is stored with the cached run:

- a **node** for each package, identified by its lockfile key and integrity;
- an **edge** for each dependency between them, including the workspace packages that depend on them.

A cached run is reused only if the current install has the same packages connected in the same way. Everything else a task reads is still fingerprinted file by file.

For pnpm, the graph is the same on every platform. That makes a second feature possible: `cache.crossPlatform`, which lets a task share cached results between platforms.

The first version supports pnpm's default (isolated) layout. Other layouts keep today's behavior.

## Motivation

- **Stale hits.** Files in `node_modules/.bin` are fingerprinted only by whether they exist. When an update changes which version a package uses but the old version stays installed for another package, `vp run` can miss it. Vite's own commit [`928e721b3`](https://github.com/vitejs/vite/commit/928e721b3) moves TypeScript from 6.0.3 to 7.0.2. After it, `tsc -p src/node` in `packages/vite` is still a cache hit that replays the TypeScript 6 result.
- **Too many files.** 41 tasks from five open-source repositories touched 101,735 paths in `node_modules`, which came from only 2,274 packages.
- **No sharing between platforms.** Paths such as `node_modules/.pnpm/@esbuild+linux-x64@0.28.2` exist on one platform only, so a file-by-file fingerprint recorded on Linux can't match on macOS.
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

`vp run api#build` runs `tsc`. Its fingerprint contains:

```
packages
  typescript@6.0.3    sha512-…
  zod@4.6.5           sha512-…

edges
  (workspace root)  typescript → typescript@6.0.3
  packages/api      zod        → zod@4.6.5

paths
  packages/api/src/index.ts    content hash
  packages/api/tsconfig.json   content hash
  …
```

Now `packages/api` moves to `zod` 4.6.6, and `packages/web` stays on 4.6.5. Both versions are installed, so `zod@4.6.5` still exists, unchanged. The edge from `packages/api` is what differs, and the task runs again:

```
~/packages/api$ tsc ○ cache miss: 'zod' changed from 4.6.5 to 4.6.6, executing
```

If only `packages/web` had moved, nothing in the fingerprint would differ and `api#build` would hit.

## Building the fingerprint

The **install state** is what pnpm records about the current `node_modules`: `node_modules/.pnpm/lock.yaml` and `node_modules/.modules.yaml`. The lockfile at the workspace root is never used in its place. After a `git pull` without an install, that lockfile describes packages that aren't on disk yet.

### 1. Sort each path into a package or a file

For every path the task accessed, after the exclusions in `cache.input`:

| Path                                                                                                                        | Recorded as                             |
| --------------------------------------------------------------------------------------------------------------------------- | --------------------------------------- |
| In a package from a registry, a tarball or git, including the package's `node_modules/.pnpm/<dir>` folder and links to it   | The package                             |
| A failed lookup of a package that has `os`, `cpu` or `libc` fields                                                          | Nothing                                 |
| In a workspace package linked from inside `.pnpm`                                                                           | The file, under its path in the package |
| In a local directory package (`file:../lib`, or an injected workspace package)                                              | The file                                |
| Anything else, such as source files, other failed lookups, `node_modules` listings, `.bin` files and `node_modules/.prisma` | The file, as today                      |

- **Failed lookups of other packages matter.** They show that a package was missing, and that installing it could change the result.
- **Failed lookups of platform packages don't.** On Linux, esbuild's search for `@esbuild/darwin-arm64` always fails. A lookup counts as one of these when the install state lists the package with `os`, `cpu` or `libc`, wherever pnpm would have put it: next to the package that needs it, in the hoist folder, or in the root `node_modules`. With `--no-optional`, pnpm leaves these packages out of the install state, so the failed lookups are recorded and a later full install is noticed.
- **A `.pnpm` folder that matches no package in the install state** is recorded file by file. pnpm shortens long folder names, and how it does so has changed between versions.
- **A file in a package that the task also wrote** is recorded file by file.

### 2. Add the nodes

- **Each package from step 1.** Its identity is:
  - its full key in the install state, including resolved peers and any patch hash, such as `vite@8.3.5(@types/node@26.6.12)`;
  - its integrity, or its resolution (such as a git commit) if it has none;
  - whether its build scripts still have to run (see below).
- **The places dependencies are looked up from.** These nodes have no identity of their own, only edges:
  - the workspace root;
  - every workspace package and local directory package the task touched;
  - pnpm's hoist folders: `node_modules/.pnpm/node_modules`, and the root `node_modules` for publicly hoisted packages.

**Build scripts.** A package counts as not built if `.modules.yaml` lists it in `ignoredBuilds` or `pendingBuilds`, or sets it to `false` in `allowBuilds`. Approving a package's build script later then causes a miss. Packages with `os`, `cpu` or `libc` fields skip this check, because pnpm may list them on one platform and not on another.

### 3. Add the edges

Add an edge between two nodes when the install state says the first depends on the second. Each edge has the name the dependency is declared under, so swapping the targets of two aliases is a change.

For the hoist folders, add only the names the task accessed. Otherwise every install would change the graph.

## Checking a cached run

A cached run is valid if all of these hold in the current install state:

1. Every recorded package exists with the same identity.
2. Every recorded edge has the same target.
3. Every recorded path has the same fingerprint, as today.

Each check in 1 and 2 is one lookup. Nothing has to walk the dependency tree.

Packages and edges that exist now but weren't recorded don't matter. If the task had looked for one, step 1 would have recorded the package, or the failed lookup.

### When there is no usable install state

- **Recording:** if the install state is missing or unreadable, isn't pnpm's isolated layout, or changes while the task runs, every path is recorded file by file, as today.
- **Checking:** a cached run with a package graph misses if there is no install state to check it against.

## Miss reasons

A changed edge or package is reported by name, once, rather than as a list of files:

| Change                                   | Reason                                      |
| ---------------------------------------- | ------------------------------------------- |
| Different version                        | `'zod' changed from 4.6.5 to 4.6.6`         |
| Same version, different peers            | `'vite' changed: its peer dependencies did` |
| Patch added, changed or removed          | `'ms' changed: its patch did`               |
| Build script approved or denied          | `'esbuild' changed: its build script did`   |
| The dependency is gone from this package | `'zod' removed`                             |

The [run plan](./dry-run.md) gets a new kind of change, and `-vv` lists unchanged packages next to unchanged files:

```json
{ "kind": "package", "name": "zod", "from": "4.6.5", "to": "4.6.6", "dependent": "packages/api" }
```

## Sharing between platforms

### Why the graph is portable

pnpm's `lock.yaml` lists the packages for every platform, installed or not. A graph recorded on Linux contains `@esbuild/linux-x64`, and that node still checks out on macOS. The rules in step 1 keep the remaining paths free of platform-specific folders and failed lookups.

A portable graph doesn't make a task's _result_ portable, so sharing is off by default.

### By default, the platform is in the cache key

The key has the OS, the architecture and, on Linux, the libc (glibc or musl). The remote cache key already has the first two. Changes:

- **libc is added.** Today, glibc and musl runs stay apart only because their file paths differ, and the graph removes that difference. It must be the libc of the machine, not the one `vp` was built for.
- **The local cache uses the same key.** A `node_modules` folder can be shared by two platforms, for example by macOS and a Linux container.

### `cache.crossPlatform`

```ts
// packages/api/vite.config.ts
import { defineConfig } from 'vite-plus';

export default defineConfig({
  run: {
    tasks: {
      typecheck: { command: 'tsc --noEmit', cache: { crossPlatform: true } },
    },
  },
});
```

`crossPlatform: true` means "this task gives the same result on every platform", and removes the platform from its cache key. It defaults to `false`. It affects the local and the remote cache.

`vp run` can't check the claim, so the documentation should say when to make it:

- **Good candidates:** type checking, linting, and bundling plain JavaScript.
- **Not suitable:** tests, because a pass on Linux would be replayed as a pass on macOS; and anything that builds or copies native binaries.

A run recorded on Linux depends on `@esbuild/linux-x64`, not on `@esbuild/darwin-arm64`. If an override changes only the macOS package, a Mac still hits the Linux run. That is what the option asks for.

### Windows

Windows can't share with macOS or Linux yet, even with `crossPlatform`. Setting the option there is harmless: the keys just differ.

- A tool from `node_modules/.bin` runs as `tsc.cmd` or through `powershell.exe`, and the command is part of the key.
- Still to be checked: pnpm links folders with junctions instead of symlinks, which may change recorded folder listings, and Git may check files out with different line endings.

The first version covers macOS and Linux. Windows can follow once commands are recorded the same way everywhere.

## Evidence

These results come from a prototype of the rules above, run against real pnpm installs and file-access traces. It isn't the Rust implementation, and it doesn't cover two of the rules: files the task writes inside a package, and an install state that changes while the task runs.

**Dependency changes.** Each scenario ran on pnpm 10.34, 11.29 and 12.30 with real installs:

| What changed                                                                 | Today     | Package graph |
| ---------------------------------------------------------------------------- | --------- | ------------- |
| Direct dependency, through a catalog                                         | miss      | miss          |
| Tool run through `.bin`                                                      | stale hit | miss          |
| Two packages swap versions of a peer dependency                              | stale hit | miss          |
| Two aliases swap targets                                                     | miss      | miss          |
| Transitive dependency, through an override                                   | miss      | miss          |
| Hoisted package, private or public                                           | miss      | miss          |
| Dependency of a `file:` package                                              | miss      | miss          |
| Optional peer dependency gets installed                                      | miss      | miss          |
| `pnpm patch`                                                                 | miss      | miss          |
| Build script approved later                                                  | miss      | miss          |
| Unrelated package updated                                                    | hit       | hit           |
| Peer dependency changed that the task never reads (nothing to run again for) | hit       | needless miss |
| File edited by hand inside `node_modules`                                    | miss      | stale hit     |

**History.** 41 tasks from void, t3code, vite, vitest and astro were checked against 962 commits that changed a lockfile. That gives 7,544 pairs of a task and a commit:

|                                 | Real dependency changes missed | Needless misses        |
| ------------------------------- | ------------------------------ | ---------------------- |
| Compare the whole install state | 0 of 1,297                     | 6,167 of 6,247 (98.7%) |
| Package graph                   | 0 of 1,297                     | 208 of 6,247 (3.3%)    |

The history check works from lockfiles: it asks whether any dependency the task resolved now resolves differently. It didn't rerun the tasks or cover hoisted packages.

**Platforms.** The same commits were installed for other platforms, and all 41 fingerprints recorded on Linux with glibc were checked against each install. Every `node_modules` entry matched, in all 41, for macOS arm64, Windows x64 and Linux with musl. The installs were made on Linux with pnpm's `--os`, `--cpu` and `--libc` options, not on real macOS or Windows machines.

**Size.** The 101,735 paths in `node_modules` become 2,274 packages, 4,725 edges and 23,107 paths. More than 90% of the remaining paths are failed lookups, which only need an existence check.

## Limitations

- **Edited packages.** A file changed by hand inside an installed package goes unnoticed. Use `pnpm patch` instead.
- **Unread peer dependencies.** A package's key includes all its peers, so updating a peer causes a miss even if the task never reads it. This explains most of the 3.3% above.
- **`pnpm-workspace.yaml`.** `vp build`, `vp test` and `vp pack` read this file, so any catalog edit is still a miss for them. In the history above, that affected 975 of the 6,247 unchanged pairs (16%), all in the two repositories that use these commands. It needs its own fix.
- **Denied build scripts.** pnpm 10 doesn't record that a script was explicitly denied, so approving it later goes unnoticed. In pnpm 11, approving a denied script takes effect only after `pnpm rebuild`; a run between the two is recorded as if the package were built.
- **Interrupted installs.** If an install stops halfway, `node_modules` and the install state may disagree. This hasn't been tested.

## Other layouts

These keep file-by-file fingerprints for now.

- **Hoisted layouts** (npm, Yarn with `node_modules`, Bun, and pnpm with `nodeLinker: hoisted`). Packages can import what they don't declare, and get whichever version is on top. Edges can't show that, so these layouts should record which package is installed at each location the task read, such as `node_modules/ms → ms@2.1.3`. For sharing between platforms, npm also needs another source: its installed lockfile leaves out other platforms' packages.
- **pnpm's global virtual store** (`enableGlobalVirtualStore: true`). Packages live outside the workspace, where `vp run` ignores file accesses. This already causes stale hits: with pnpm 11 and 12, updating a transitive dependency is still a cache hit. A package graph can fix it, once paths in the store can be mapped back to packages.

## Implementation

1. **Read the install state** in a new crate or module: parse `lock.yaml` and `.modules.yaml`, and map `.pnpm` folder names to package keys for pnpm 10, 11 and 12. Read it at most once per `vp run`, and again only when the files change.
2. **Record the graph** in `PostRunFingerprint` next to `inferred_inputs`. It belongs in the cache value, not the key, because it is known only after a run.
3. **Check the graph** before the paths. It is cheaper, and gives a better miss reason.
4. **Add the platform to `CacheEntryKey`**, with libc, and leave it out for `crossPlatform` tasks. It replaces `os` and `arch` in the remote cache's `KeyHeader`.
5. **Add `crossPlatform`** to the task's `cache` config, and document it.

Steps 1 to 4 must ship together: without libc in the key, the graph would let glibc and musl machines share results. Step 5 can follow. The cache schema version goes up, so existing cached runs are not reused.

Before release:

- **Measure the cost of reading the install state.** In the five repositories, `lock.yaml` is 0.5 to 1.1 MB, and a cache hit must not get slower.
- **Test a real remote cache hit** from macOS to Linux and back.
- **Cover the scenarios above** with end-to-end tests.

## Alternatives

- **Hash the whole lockfile.** Simple and safe, but almost any dependency update reruns every task, as the 98.7% above shows.
- **Record packages without the edges from workspace packages.** This misses changes when both versions stay installed, as in the [example](#example).
- **Compare only the peers a task read.** This cuts needless misses from 3.3% to 0.4% in the history check, but needs a walk through both dependency trees instead of single lookups. It can be added later.
- **Add every platform's optional packages to the graph.** Not needed for pnpm, because a recorded package can be looked up on any platform. It gave the same results.

## Open questions

- **Exclusions.** With `input: [{ auto: true }, '!**/node_modules/**']`, should dependency updates be ignored? This RFC says yes: exclusions apply first, as they do today. The alternative is to record packages anyway and apply exclusions only to files.
- **The option's name.** `crossPlatform: true` describes the task. `platform: false` would describe the key.
