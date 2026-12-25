# RFC: Fingerprinting third-party dependencies

## Summary

A task's third-party dependencies are fingerprinted by **what the task touched, compared by content, under names that don't depend on the machine**. Seven general rules cover every layout. Three small layout-specific rules cover what differs between package managers.

The starting idea was to use the package manager's identity of a package (name, version, integrity) _instead of_ file contents. The experiments don't support that part:

- **An identity doesn't prove what is on disk.** In 35 of 98 cases where a cache entry had to miss, comparing identities gave a false hit ([why](#why-contents-and-not-identities)).
- **Contents are cheap.** Hashing all 4,100 third-party files (67 MB) that a build, a typecheck, a test run and a lint touched takes 28 ms from the page cache and 424 ms from a cold disk, on one thread.
- **Names and links are where the problems are.** Today's false hits all come from links, launchers and stores outside the workspace, not from hashing.

So the package manager's knowledge supplies the names and the links, and the contents stay the truth.

Results over 14 layouts, with real installs (462 cases, [details](#results)):

|                       | False hits (98 cases must miss) | False misses (364 cases must hit) |
| --------------------- | ------------------------------- | --------------------------------- |
| `vp run` today        | 32                              | 0                                 |
| Package identity only | 35                              | 18                                |
| These rules           | **0**                           | 10, all one rare combination      |

The rules make three deliberate exceptions, such as not comparing where the global store is located. They are listed under [What the rules knowingly ignore](#what-the-rules-knowingly-ignore).

### `vp run` gives false hits today

These are bugs in the current version, whatever happens to the rest of this RFC. The first affects pnpm's default layout in pnpm 10, 11 and 12:

```bash
# pnpm-workspace.yaml has `catalog: { typescript: 5.9.3 }`; the app has `"typescript": "catalog:"`
vp run typecheck        # tsc --noEmit: passes, and is cached
# change the catalog to 6.0.3, then
pnpm install
vp run typecheck        # cache hit: "passes"
pnpm exec tsc --noEmit  # error TS5107: Option 'moduleResolution=node10' is deprecated …
```

pnpm leaves the old version's folder in `node_modules/.pnpm`, so every file recorded for it still matches. Only the link to it changed, and links aren't recorded.

| False hit today                                                                              | Where it was reproduced                                                   | Fixed by |
| -------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------- | -------- |
| A dependency is upgraded without its dependant's `package.json` changing (catalog, override) | pnpm 10, 11 and 12, bun isolated                                          | Rule 3   |
| Anything changes in a package kept in a global store                                         | pnpm 13 prerelease (the default there), pnpm 12 and bun when it's enabled | Rule 2   |
| A launcher in `.bin` leads to another package or version                                     | npm, yarn 1, pnpm 12, bun                                                 | Rule 6   |
| A file changes in a package linked from another checkout                                     | pnpm `link:`                                                              | Rule 2   |

## Terms

- **Store directory**: a folder where a package manager keeps one installed copy, such as `node_modules/.pnpm/react-dom@19.2.0_react@19.2.0`. npm's default layout, yarn 1 and other hoisted layouts have none.
- **Global store**: store directories outside the workspace, shared between projects.
- **Fact**: one thing a run learned from the file system. An entry holds the facts of the run that made it. A lookup checks each on the current disk; the entry is a hit when all of them still hold.

## General layer: every layout

### 1. Compare files by content

A file in a package is compared by the hash of its content, and only if the task read it. Name, version, integrity and lockfiles are never compared in its place.

**Without it.** A developer adds a `console.log` to `node_modules/is-number/index.js`, then installs an unrelated package. The identity is still `is-number@6.0.0` with the same integrity, so an entry from before the edit would hit. [More cases](#why-contents-and-not-identities).

**Cost.** Reading the files once per run, as today. It's as precise as a version check in practice, because upgrading a package changes the `package.json` that Node.js and TypeScript read.

### 2. A dependency is an input wherever it is stored

Files in a global store, or in a package linked from outside the workspace, are inputs like those inside the workspace. Other paths outside the workspace stay excluded, as today.

**Without it.** With pnpm 12 and `enableGlobalVirtualStore: true`, patching the indirect dependency `is-number` and reinstalling still replays the unpatched result. `vp run` drops every path outside the workspace, so nothing below the first link was recorded. pnpm 13 turns the global store on by default, which would turn this into the common case: about 85% of the projects sampled [below](#layouts-and-settings-in-real-projects) use pnpm.

**Cost.** None between equal installs: the same facts hold on a second machine with another home folder and workspace path. After an upgrade, a global store misses a little more often, because its directory names cover everything below a package ([numbers](#known-false-misses)).

### 3. Where a link leads is an input

Paths are followed the way the operating system follows them, one link at a time. Every link crossed is a fact: its place, and the place it leads to. This covers links between packages, links to workspace packages, and `..` after a link.

**Without it.** `react` goes from 19.2.0 to 19.2.1 through a catalog, while `react-dom` stays. The app's link now leads to another copy of `react-dom`:

```
before  packages/app/node_modules/react-dom → node_modules/.pnpm/react-dom@19.2.0_react@19.2.0/node_modules/react-dom
after   packages/app/node_modules/react-dom → node_modules/.pnpm/react-dom@19.2.0_react@19.2.1/node_modules/react-dom
```

Both copies have the same files, and the old one stays on disk. A real run throws `Incompatible React versions`; `vp run` replays `rendered true`. `node_modules/is-odd/../is-number/package.json` fails the same way: the `..` is applied to the text of the path, so the wrong file is tracked.

**Cost.** 58 to 135 link facts per task in the realistic app, next to 1,100 to 3,100 other facts.

### 4. What wasn't found is an input

A path that was looked up and didn't exist is a fact, at the exact place it was looked for. This is today's behaviour, kept.

**Without it.** `debug` tries to load `supports-color`, which isn't installed. Then an unrelated workspace package adds it. In npm, yarn 1 and bun hoisted it lands in the root `node_modules`; `debug` finds it and goes from 6 colours to 76. Nothing the task had read changed.

**Cost.** Whether a `node_modules` folder exists is a fact too, even if it holds only a tool's cache. In the React app with npm, ESLint missed on the second machine because Vitest had created `packages/web/node_modules/.vite` on the first before ESLint ran. `vite build` and `tsc` notice the folder too. The same happens today. Treating the two states as equal [isn't safe](#relaxations-left-out).

### 5. A folder listing is an input by names and kinds

When a task lists a folder, the names in it and whether each is a file, folder or link are the fact. This is today's behaviour, kept. The names that `vp run` already leaves out, `.vite-temp` and `.pnpm-workspace-state-*`, stay left out. No others are added.

**Without it.** TypeScript 5 lists `node_modules/@types` and loads everything in it. When another package adds `@types/jquery`, a correct `declare const $` becomes `error TS2451: Cannot redeclare block-scoped variable '$'`.

**Cost.** `vp run build`, `vp run test`, `vp run build`: the second build misses once with `'.vite' added in 'packages/web/node_modules'`. Vitest created the folder, and Tailwind's scanner lists its parent. The same happens today.

### 6. A launcher is an input

Tools are started through `node_modules/.bin`. Where the launcher is a link, both the link (rule 3) and the content of the file it leads to (rule 1) are facts, even if the tracer only saw the launcher's own path. Where it's a script, its text is compared after every location in it is rewritten by rule 7. Today only its existence is compared.

**Without it.** With npm, `.bin/esbuild` leads straight to a native program. Upgrading esbuild from 0.25.0 to 0.25.5 replaces that program at the same path, and `esbuild --version` replays `0.25.0`. With npm and yarn 1, when another installed dependency starts to provide the same command, it takes over the launcher, and the old tool's output is replayed.

**Cost.** None measured. pnpm's scripts contain absolute paths, but match between machines after rewriting.

### 7. Locations are not inputs, names are

Paths are written relative to the workspace root, or to the global store as `<store>/…`. Nothing else is dropped: the name of a store directory, with its versions and peers, stays part of the path.

**Without the first half.** A global store lives under the user's home folder, so no two machines would match.

**Without the second half.** Store directory names end up in build output. In the test app, 141 of 143 sources in Vite's source map name one, as do 208 comment lines in an unminified esbuild bundle:

```
// ../../node_modules/.pnpm/@tanstack+router-core@1.139.10/node_modules/@tanstack/router-core/dist/esm/utils.js
```

Ignoring the peer part of the names would replay output with outdated paths. It would also save little: modelled on real lockfile histories, keeping it adds 1.0 point of misses per lockfile commit in t3code (6.6% to 7.6%) and 1.7 points in vite-plus (26.2% to 27.9%).

**Accepted gap.** See [What the rules knowingly ignore](#what-the-rules-knowingly-ignore).

## Layout-specific layer

### 8. Finding a global store

| Layout            | Where its location comes from                                       |
| ----------------- | ------------------------------------------------------------------- |
| pnpm global store | `virtualStoreDir` in `node_modules/.modules.yaml`                   |
| bun global store  | The parent of the folders that links in `node_modules/.bun` lead to |

**Without it.** Rule 7 couldn't tell the store from any other folder, and would have to write paths that differ per machine.

### 9. pnpm shortens long names

pnpm cuts a store directory's name at `virtualStoreDirMaxLength` characters and appends a hash. The default is 60 on Windows and 120 elsewhere. Shortened names are replaced by the full name, computed from the keys in `node_modules/.pnpm/lock.yaml`.

**Without it.** With the limit set to 60 on one of two Linux machines, all four tools missed. With the rule, every third-party fact held. In five real lockfiles, 3.8% to 15.1% of names are longer than 60 characters.

This only matters between Windows and other systems, or when the setting differs. Entries aren't shared across systems today, so **it can wait** until they are.

### 10. Package manager state

`node_modules/.modules.yaml` is compared by existence only, as today: it holds timestamps and absolute paths. The other state files (`.pnpm/lock.yaml`, `.package-lock.json`, `.yarn-state.yml`, `.package-map.json`, `.yarn-integrity`, `.pnp.cjs`) are ordinary files under rule 1. In npm's default layout, pnpm isolated and yarn they were byte-identical between two machines, except for `.pnp.cjs`, which contains the path to yarn's cache in the home folder.

**Without it.** A task that reads `.modules.yaml` would miss after every install.

**Cost.** A task that reads one of the others misses on every lockfile change. None of the four real tools did. Vite's dependency optimizer reads them, so a task that runs it would, such as Vitest with `deps.optimizer` enabled.

### What each layout needs

| Layout                                                          | Rules used       | Notes                                                    |
| --------------------------------------------------------------- | ---------------- | -------------------------------------------------------- |
| npm, yarn 1, yarn 4 `node-modules`, bun hoisted, pnpm `hoisted` | 1–7              | No store directories                                     |
| pnpm isolated (default up to pnpm 12)                           | 1–7, 9, 10       | Old copies stay on disk, so rule 3 is essential          |
| pnpm global store (default from pnpm 13)                        | 1–8, 10          | Names are hashes of a package and everything below it    |
| bun isolated                                                    | 1–7, 8 if global | No record of what is installed; none is needed           |
| npm `linked`, yarn 4 `pnpm`                                     | 1–7              |                                                          |
| yarn PnP                                                        | 1                | `.pnp.cjs` is an ordinary input: sound, but misses often |

## Why contents and not identities

To use an identity in place of a hash, the runner must know that the copy on disk is the published one. Each of these breaks that. All were reproduced on Linux:

| Same identity, different files                 | What was seen                                                                                                                                       |
| ---------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------- |
| A dependency is edited in place                | The edit survived a later `add` of another package in 7 of 12 layouts                                                                               |
| Another project on the machine edits it        | bun and yarn's `pnpm` linker: a **fresh install** in a second project contains the edit. Hardlinks also carried later edits over in 7 of 11 layouts |
| `patch-package` patches it                     | The installed code changes; the lockfile doesn't                                                                                                    |
| Its build script is allowed or not             | `esbuild/bin/esbuild` is a 10 MB program or a 9 KB script; pnpm's lockfile and installed state are identical                                        |
| It's a `file:` dependency                      | New contents, same lockfile and installed state in pnpm, npm and bun                                                                                |
| bun's `patchedDependencies` patch is edited    | `bun.lock` names the patch file but not its contents; the installed code changes and the lockfile doesn't                                           |
| The package manager keeps no usable record     | bun writes no installed state. npm's `linked` state lacks the integrity after an install from a lockfile, and has it after one without              |
| The lockfile changed but nobody ran an install | `npm install --package-lock-only` updates the lockfile and leaves the old package installed                                                         |

**Timestamps can't close the gap.** The obvious check is "no file is newer than the package manager's last install". In all 7 layouts where an edit survived, that later install made the edited file look older than the install. With npm, this also hides a `patch-package` patch as soon as another package is added.

**So the runner has to hash a file once to trust it, and then it has the hash.** An identity could save only that first read. If lookups need to be faster, keep the hashes instead: `vp run` already reuses a file's hash within one run while its version (inode, size and times) is the same. Keeping that map across runs would replace reading with checking versions:

| Four tasks, 4,100 files, 67 MB | Hash the files              | Check their versions |
| ------------------------------ | --------------------------- | -------------------- |
| Page cache, 1 thread           | 28.5 ms                     | 4.8 ms               |
| Cold disk, 4 threads           | 161 ms (424 ms on 1 thread) | 48 ms                |

This is optional and independent of the rules. A whole lookup takes 15 to 19 ms per task today, process start included. These are Linux numbers; opening files may cost more on macOS and Windows, so measure there before deciding.

## What is covered

### Layouts and settings in real projects

The [vite-task-usages](https://github.com/wan9chi/vite-task-usages) data doesn't record package managers, so they were looked up for 600 of its 1,967 repositories. Of the 382 with a readable `packageManager` field:

| pnpm 12 | pnpm 10 | pnpm 11 | pnpm 9 | bun | npm | yarn |
| ------- | ------- | ------- | ------ | --- | --- | ---- |
| 140     | 91      | 90      | 2      | 37  | 18  | 4    |

npm is probably under-counted, since its users set that field less often. Of about 4,500 `pnpm-workspace.yaml` files that mention `vite-plus`, about 600 set `patchedDependencies`, 83 the hoisted linker, 18 injected workspace packages, and 11 enable the global store.

### Known false misses

| Case                                                                              | Cost                                                                                                             |
| --------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------- |
| A touched package is upgraded, though the result stays the same                   | Per lockfile commit, 7.6% of tasks in t3code and 27.9% in vite-plus (modelled). Hashing the whole lockfile: 100% |
| Global store: something below a touched package changes, though it wasn't touched | At most 9.3% and 31.7% instead                                                                                   |
| `file:` dependency in pnpm's global store                                         | Never matches on another machine: the store directory's name depends on the project's location                   |
| Global store: another Node.js major version                                       | Packages with build scripts, and packages that depend on them, get new names                                     |
| Another operating system                                                          | See below                                                                                                        |
| A package linked from outside the workspace                                       | Matches only if it's at the same relative location                                                               |
| A tool's cache is the only thing in a `node_modules` folder, on one machine only  | Noticed by 3 of 4 tasks in the React app with npm. Same as today                                                 |
| yarn PnP                                                                          | Every lockfile change, and other machines unless `enableGlobalCache` is off                                      |
| The `hoist` setting differs between machines                                      | Full miss. The setting is normally in the repository                                                             |

**Across operating systems**, the rules go as far as the tools allow. For the same lockfile installed for macOS arm64, all third-party facts of the Linux `tsc` and ESLint runs held. Those of `vite build` and Vitest didn't, because they load a native program for Linux. The remote cache key contains the system and architecture, so nothing is shared today either way.

### What the rules knowingly ignore

Soundness has three exceptions. Without them, entries would rarely be shared between machines, or would miss after every install or build. All three exist today; the rules only extend the first to the global store.

| Ignored                                                                | When it would give a wrong result                                                                                                                                                          |
| ---------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| Where the workspace and the global store are located                   | A task writes the location into its output. With a global store, Vite's source maps do: they contain `../../../../../home/.local/share/pnpm/store/…`, which is replayed on another machine |
| The content of `.modules.yaml`                                         | A task prints or acts on pnpm's install settings                                                                                                                                           |
| `.vite-temp` and `.pnpm-workspace-state-*` in a `node_modules` listing | A task acts on whether these are present                                                                                                                                                   |

The first is a choice. Adding the store's location to the entry would close it, but then only machines with the same home folder and workspace path could share entries.

### Relaxations left out

Two more would remove false misses. Both were tried, and both gave a false hit where today's `vp run` correctly misses, so they are not part of the rules:

| Relaxation                                                               | What it would save          | False hit it gives                                                                                 |
| ------------------------------------------------------------------------ | --------------------------- | -------------------------------------------------------------------------------------------------- |
| A missing `node_modules` equals one that holds no packages               | The npm misses under rule 4 | A script that checks `existsSync('node_modules')` replays `not installed` once the folder is there |
| `.vite` and `.cache` are left out of listings of a `node_modules` folder | The extra miss under rule 5 | A script that lists the caches in `node_modules` replays a list without the new one                |

In the [results](#results) below, they changed nothing: the totals are the same with and without them.

### Not covered

- **Things the tracer can't see**, such as macOS system programs. Unchanged.
- **Downloads outside the workspace**, such as Playwright's browsers, and the version of Node.js. Unchanged.
- **Windows and macOS runs.** Everything here ran on Linux. `.cmd` and `.ps1` launchers and directory junctions follow the same rules, but haven't been tested.

## Results

A prototype of the rules was run against the real `vp run` and an identity-only scheme. In each case, one machine installs the workspace and runs a task; a second, with another home folder and path, installs it with one change; then each scheme says whether the first machine's entry holds. The expected answer comes from running the task and comparing the installed files. The identity-only scheme compares name, version, integrity and patch hash of every package the task touched, as recorded by the package manager.

Each cell is _false hits / false misses_.

| Change                                           | Cases | Today | Identity only | These rules |
| ------------------------------------------------ | ----- | ----- | ------------- | ----------- |
| None, other machine                              | 69    | 0 / 0 | 0 / 4         | 0 / 2       |
| None, installed twice                            | 69    | 0 / 0 | 0 / 4         | 0 / 2       |
| Unrelated package upgraded                       | 69    | 0 / 0 | 0 / 4         | 0 / 2       |
| Unrelated package added                          | 69    | 0 / 0 | 0 / 4         | 0 / 2       |
| Only the app and what it needs installed         | 48    | 0 / 0 | 0 / 0         | 0 / 2       |
| A cache folder left in `node_modules`            | 28    | 0 / 0 | 0 / 2         | 0 / 0       |
| Indirect dependency upgraded                     | 14    | 3 / 0 | 0 / 0         | 0 / 0       |
| Dependency edited in place                       | 14    | 3 / 0 | 13 / 0        | 0 / 0       |
| Dependency edited, then an unrelated install     | 14    | 3 / 0 | 9 / 0         | 0 / 0       |
| Peer upgraded, dependant unchanged               | 14    | 7 / 0 | 0 / 0         | 0 / 0       |
| Optional peer added by another workspace package | 14    | 2 / 0 | 0 / 0         | 0 / 0       |
| `file:` dependency edited                        | 14    | 0 / 0 | 13 / 0        | 0 / 0       |
| Native tool upgraded                             | 13    | 9 / 0 | 0 / 0         | 0 / 0       |
| Build script no longer allowed                   | 13    | 5 / 0 | 0 / 0         | 0 / 0       |

The 10 false misses are the `file:` dependency in pnpm's global store. The identity scheme's false misses are npm's `linked` layout recording integrity inconsistently.

Layouts: pnpm 10.34, 11.29 and 12.30 isolated; pnpm 12 hoisted and global store; pnpm 13.0 alpha; npm 12.2 default and linked; yarn 1.22; yarn 4.19 `node-modules` and `pnpm`; bun 1.5 isolated, hoisted and global store. PnP was checked by hand. pnpm's name limit was also tried, in 15 more cases that all hit in every scheme: the names in this small workspace are too short to show the problem.

The small tasks above don't show everything. A React app with Vite, TypeScript, Vitest, ESLint and Tailwind was run the same way in four layouts. It gave three kinds of false miss: rule 9 fixes one, and the ones under rules 4 and 5 remain.

## About the supplied data

- **The layout already carries over better than assumed.** With the same lockfile, package manager and settings, the current fingerprint held on a second machine for every third-party file in the React app, except in the npm case under rule 4. (`tsc` and Vitest still missed there, because they list the app's own folder and only the first machine had built `dist`.) What stops entries from being shared is narrower: name limits, cache folders, native programs, and dependency upgrades.
- **The fixtures can't show the worst bug.** Each is a single fresh install. Rule 3's false hits need a second install that leaves old copies behind.
- **`pnpm-install-variants/os_linux_x64` is identical to the macOS baseline**: the override had no effect. The `linux_x64_flag` and `win32_x64_flag` variants do differ.
- **The remote-cache simulation reads imports from source code** instead of tracing tasks. Its "ideal per file" result is the version of each direct dependency, not files. It shows that most tasks survive a lockfile commit (59.6% hits in t3code and 32.6% in void with per-task closures, against 0.2% and 0% for the whole lockfile), but can't rank fine-grained designs.
- **The upgrade costs here are modelled too**: the packages that the four traced tools touched, applied to 556 lockfile versions of t3code and 212 of vite-plus.

## Suggested order

1. **Rule 3.** It fixes false hits in the layout most users have.
2. **Rule 6**, which fixes the remaining false hits in npm, yarn 1 and bun.
3. **Rules 2, 7 and 8 together**, before pnpm 13 is released. The global store can't be tracked portably without all three.
4. **Rule 9**, if entries are ever shared between Windows and other systems.

Rules 1, 4, 5 and 10 need no change. Rules 2, 3 and 6 change what an entry holds, so they need a new cache schema version.
