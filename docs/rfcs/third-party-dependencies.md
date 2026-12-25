# RFC: Fingerprinting third-party dependencies

## Summary

For each third-party package a task touched, compare **what the package manager says it is**: name, version, integrity and patch. Hash the touched files only where that record is missing or can't be trusted. Links, failed lookups and launchers are compared too, because they decide _which_ package a task gets.

Eight general rules cover every layout. Four small layout-specific rules cover what differs between package managers.

A prototype was tested on 14 layouts with real installs (2,113 cases, [details](#results)):

|                             | False hits (233 cases must miss) | False misses (1,880 cases must hit) |
| --------------------------- | -------------------------------- | ----------------------------------- |
| `vp run` today              | 26                               | 14                                  |
| Same rules, hash every file | 0                                | 50                                  |
| **These rules**             | **0**                            | **20**                              |

Compared with hashing every file, a lookup has a third of the facts to check and takes about a seventh of the time ([numbers](#what-identities-save)).

### Assumption: nobody edits `node_modules`

After an install, only the package manager changes installed packages. Editing them by hand or with `patch-package` isn't supported: the task's old result is replayed, without a warning. `patchedDependencies` in pnpm, npm and bun, and yarn's `patch:` protocol, are supported.

Few projects are affected. A code search for `package.json` files that mention `vite-plus` found `patch-package` in 12, and `patchedDependencies` in about 600 `pnpm-workspace.yaml` files.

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
| A dependency is upgraded without its dependant's `package.json` changing (catalog, override) | pnpm 10, 11 and 12, bun isolated                                          | Rule 4   |
| Anything changes in a package kept in a global store                                         | pnpm 13 prerelease (the default there), pnpm 12 and bun when it's enabled | Rule 3   |
| A launcher in `.bin` leads to another package or version                                     | npm, yarn 1, pnpm 12, bun                                                 | Rule 7   |
| A file changes in a package linked from another checkout                                     | pnpm `link:`                                                              | Rule 3   |

## Terms

- **Identity**: a package's name, version, integrity and, if it's patched, patch hash.
- **Installed state**: the file in which a package manager records what it installed, such as `node_modules/.package-lock.json`. The lockfile says what _should_ be installed.
- **Store directory**: a folder with one installed copy, such as `node_modules/.pnpm/react-dom@19.2.0_react@19.2.0`. npm's default layout and other hoisted layouts have none.
- **Global store**: store directories outside the workspace, shared between projects.
- **Fact**: one thing a run learned from the file system. An entry holds the facts of the run that made it, and is a hit when all of them still hold.

## General layer: every layout

### 1. A touched package is an input by its identity

If a task touches anything in a package, the fact is the package's place and identity:

```
node_modules/.pnpm/react@19.2.0/node_modules/react   react@19.2.0 sha512-…
```

This one fact replaces all others inside the package: files read, files looked for and not found, and folders listed. A package's own `node_modules` folder isn't part of it, and neither is a listing of the package's top folder, because other installs can change those.

The version in the package's own `package.json` must match the record. If it doesn't, the record describes another install, and rule 2 applies.

**Without it.** Every file is a fact. In the React app, `vite build` reads 2,374 files in 49 packages, so its entry holds 3,057 third-party facts instead of 507.

**Without the version check.** With bun, there is only the lockfile to go by. `bun install --lockfile-only` moves it from `plain@1.0.0` to `1.0.1` while 1.0.0 stays installed. A task that runs now would store its result under 1.0.1, and replay it once 1.0.1 is really installed.

**Without the patch hash.** A patch changes from `one` to `two`. Name, version and integrity stay the same, and the output of `one` is replayed.

**Cost.** An upgrade is a miss even if the files the task read didn't change. In practice Node.js and TypeScript read the package's `package.json`, so hashing files would miss too.

### 2. No trustworthy identity: hash the touched files

Every touched file is hashed, and failed lookups and listings are facts, as for source files. This applies to:

| Case                                                         | Why the identity isn't enough                                                                        |
| ------------------------------------------------------------ | ---------------------------------------------------------------------------------------------------- |
| `file:` and `link:` dependencies, including `file:` tarballs | Their contents change without a new version                                                          |
| Git dependencies, and tarballs from a URL                    | A git package may be built on the machine, and a URL can serve other contents under the same version |
| Packages with a build script                                 | [No record says reliably whether it ran](#why-build-config-isnt-part-of-the-identity)                |
| Patched packages in npm, and in yarn's `pnpm` linker         | The record can be ahead of the disk, see rule 9                                                      |
| Packages inside a package that bundles its dependencies      | They came from the outer package's tarball, not from the registry                                    |
| Anything in `node_modules` that isn't an installed package   | Generated code, such as Prisma's `.prisma/client`, has no identity                                   |

A package has a build script if its `package.json` has `preinstall`, `install` or `postinstall`, or if it contains a `binding.gyp`. For packages with an identity, the identity is compared as well.

**Without it.** `"dep": "file:../../vendor/dep"` exports `v1`. The developer changes it to `v2` and reinstalls. With pnpm 10, pnpm 12 and npm, both the lockfile and the installed state are byte-identical, so `v1` would be replayed.

**Cost.** Few packages need it:

- In the React app, 1 of 259 installed packages has a build script (esbuild), and 2 of the 4 tasks touch it.
- In t3code, 7 of 2,649 packages in the lockfile are `file:`. In vite-plus, 0 of 1,302.
- A build script that compiles native code may give different bytes on each machine, and so a miss. This wasn't measured.

### 3. A dependency is an input wherever it is stored

Packages in a global store, or linked from outside the workspace, are inputs like those inside the workspace. Other paths outside the workspace stay excluded, as today.

**Without it.** With pnpm 12 and `enableGlobalVirtualStore: true`, upgrading the indirect dependency `is-number` still replays the old result. `vp run` drops every path outside the workspace, so nothing below the first link was recorded. The pnpm 13 prerelease turns the global store on by default, which would make this the common case: about 85% of the projects sampled [below](#layouts-and-settings-in-real-projects) use pnpm.

**Cost.** None between equal installs. After an upgrade, a global store misses a little more often, because its directory names cover everything below a package ([numbers](#known-false-misses)).

### 4. Where a link leads is an input

Paths are followed the way the operating system follows them, one link at a time. Every link crossed is a fact: its place, and the place it leads to. This covers links between packages, links to workspace packages, and `..` after a link.

**Without it.** `react` goes from 19.2.0 to 19.2.1 through a catalog, while `react-dom` stays. The app's link now leads to another copy of `react-dom`:

```
before  packages/app/node_modules/react-dom → node_modules/.pnpm/react-dom@19.2.0_react@19.2.0/node_modules/react-dom
after   packages/app/node_modules/react-dom → node_modules/.pnpm/react-dom@19.2.0_react@19.2.1/node_modules/react-dom
```

Both copies have the same identity, and the old one stays on disk. A real run throws `Incompatible React versions`; `vp run` replays `rendered true`.

**Cost.** 58 to 135 link facts per task in the React app.

### 5. What wasn't found is an input

A path that was looked up and didn't exist is a fact, at the exact place it was looked for. This is today's behaviour. Lookups inside a package with an identity are covered by rule 1 instead.

**Without it.** `debug` tries to load `supports-color`, which isn't installed. Then an unrelated workspace package adds it. In npm, yarn 1 and bun hoisted it lands in the root `node_modules`; `debug` finds it and goes from 6 colours to 76. No package the task had touched changed.

**Cost.** Whether a `node_modules` folder exists is a fact too, even if it holds only a tool's cache. In the React app with npm, ESLint missed on the second machine because Vitest had created `packages/web/node_modules/.vite` on the first before ESLint ran. The same happens today. Treating the two states as equal [isn't safe](#relaxations-left-out).

### 6. A folder listing is an input by names and kinds

When a task lists a folder outside a package, the names in it and whether each is a file, folder or link are the fact. This is today's behaviour, including the names left out of a `node_modules` folder: `.vite-temp` and `.pnpm-workspace-state-*`.

**Without it.** TypeScript 5 lists `node_modules/@types` and loads everything in it. When another package adds `@types/jquery`, a correct `declare const $` becomes `error TS2451: Cannot redeclare block-scoped variable '$'`.

**Cost.** `vp run build`, `vp run test`, `vp run build`: the second build misses once with `'.vite' added in 'packages/web/node_modules'`. Vitest created the folder, and Tailwind's scanner lists its parent. The same happens today.

### 7. A launcher is an input

Tools are started through `node_modules/.bin`. Where the launcher is a link, the link (rule 4) and the package it leads to (rule 1) are facts, even if the tracer only saw the launcher's own path. Where it's a script, its text is compared after every location in it is rewritten by rule 8. Today only its existence is compared.

**Without it.** With npm, `.bin/esbuild` leads straight to a native program. Upgrading esbuild from 0.25.0 to 0.25.5 replaces that program at the same path, and `esbuild --version` replays `0.25.0`. With npm and yarn 1, when another installed dependency starts to provide the same command, it takes over the launcher, and the old tool's output is replayed.

**Cost.** None measured. pnpm's scripts contain absolute paths, but match between machines after rewriting.

### 8. Locations are not inputs, names are

Paths are written relative to the workspace root, or to the global store as `<store>/…`. Nothing else is dropped: the name of a store directory, with its versions and peers, stays part of the path.

**Without the first half.** A global store lives under the user's home folder, so no two machines would match.

**Without the second half.** Store directory names end up in build output. In the React app, 141 of 143 sources in Vite's source map name one, as do 208 comment lines in an unminified esbuild bundle:

```
// ../../node_modules/.pnpm/@tanstack+router-core@1.139.10/node_modules/@tanstack/router-core/dist/esm/utils.js
```

Ignoring the peer part of the names would replay output with outdated paths. It would also save little: modelled on real lockfile histories, keeping it adds 1.0 point of misses per lockfile commit in t3code (6.6% to 7.6%) and 1.7 points in vite-plus (26.2% to 27.9%).

**Accepted gap.** See [What the rules knowingly ignore](#what-the-rules-knowingly-ignore).

## Layout-specific layer

### 9. Where the identity is recorded

Each touched package is looked up in the installed state, by its location in npm and by name and version elsewhere. The lockfile is the fallback where there is no installed state, or where the state lacks the integrity.

| Package manager     | Name, version, integrity                                                            | Patch                                                           |
| ------------------- | ----------------------------------------------------------------------------------- | --------------------------------------------------------------- |
| pnpm, every layout  | `node_modules/.pnpm/lock.yaml`                                                      | `patchedDependencies` in the same file                          |
| npm                 | `node_modules/.package-lock.json`; `linked` may lack integrity: `package-lock.json` | `patched` in the same file, **and rule 2**                      |
| yarn 1              | `node_modules/.yarn-integrity`, with `yarn.lock` for version and integrity          | Not supported by yarn 1                                         |
| yarn `node-modules` | `node_modules/.yarn-state.yml`, with `yarn.lock` for the checksum                   | The patched package has its own checksum                        |
| yarn `pnpm`         | No installed state: `yarn.lock`                                                     | The patched package has its own checksum, **and rule 2**        |
| bun                 | No installed state: `bun.lock`                                                      | The file `.bun-tag-<hash>` that bun leaves in a patched package |

Looking up by name and version is ambiguous if a workspace has the same package from two sources, such as the registry and `file:`, or patched and unpatched in yarn. Rule 2 then applies to all copies. npm records URL tarballs by location and with their integrity, so there the identity is enough.

**Without the exception for npm.** npm writes the new patch hash into its installed state even when it doesn't apply the patch:

```
npm install                       # state: patch one   disk: patch one
# edit the patch from "one" to "two"
npm install --package-lock-only   # state: patch two   disk: patch one
npm install                       # state: patch two   disk: patch one
```

A result made with patch one would be replayed on a machine that has patch two. pnpm, bun and yarn's `node-modules` linker recorded what was on disk in the same test.

**Without the fallback.** npm's `linked` layout omits the integrity after an install from a lockfile, and has it after one without. Two equal installs would never match.

**Not covered.** `bun.lockb`, bun's older binary lockfile, can be left out at first. Without a readable record, rule 2 applies.

### 10. Finding a global store

| Layout            | Where its location comes from                                       |
| ----------------- | ------------------------------------------------------------------- |
| pnpm global store | `virtualStoreDir` in `node_modules/.modules.yaml`                   |
| bun global store  | The parent of the folders that links in `node_modules/.bun` lead to |

pnpm names the folder of a `file:` dependency after the project's location: `<store>/@/dep/directory/<hash>/…`. The hash is left out, as long as only one folder of that name is in use.

**Without it.** Rule 8 couldn't tell the store from any other folder. Without leaving out the hash, tasks that use a `file:` dependency never match on another machine. That accounts for 36 of the 50 false misses of "hash every file" above.

### 11. pnpm shortens long names

pnpm cuts a store directory's name at `virtualStoreDirMaxLength` characters and appends a hash. The default is 60 on Windows and 120 elsewhere. Shortened names are replaced by the full name, computed from the keys in `node_modules/.pnpm/lock.yaml`.

**Without it.** With the limit set to 60 on one of two Linux machines, all four tools missed. With the rule, every package and link matched. In five real lockfiles, 3.8% to 15.1% of names are longer than 60 characters.

This only matters between Windows and other systems, or when the setting differs. Entries aren't shared across systems today, so **it can wait** until they are.

### 12. Tasks that read the package manager's own files

`node_modules/.modules.yaml` is compared by existence only, as today: it holds timestamps and absolute paths. If a task itself reads another state file, that file is an ordinary input.

**Without it.** A task that reads `.modules.yaml` would miss after every install.

**Cost.** A task that reads one of the others misses on every lockfile change. None of the four real tools did. Vite's dependency optimizer reads them, so a task that runs it would, such as Vitest with `deps.optimizer` enabled.

### What each layout needs

| Layout                                                          | Rules used | Notes                                                             |
| --------------------------------------------------------------- | ---------- | ----------------------------------------------------------------- |
| npm, yarn 1, yarn 4 `node-modules`, bun hoisted, pnpm `hoisted` | 1–9        | No store directories                                              |
| pnpm isolated (default up to pnpm 12)                           | 1–9, 11    | Old copies stay on disk, so rule 4 is essential                   |
| pnpm global store (default in the pnpm 13 prerelease)           | 1–10       | Directory names are hashes of a package and everything below it   |
| bun isolated                                                    | 1–9        | Plus 10 with its global store                                     |
| npm `linked`, yarn 4 `pnpm`                                     | 1–9        |                                                                   |
| yarn PnP                                                        | none       | Tasks read `.pnp.cjs`, an ordinary input: sound, but misses often |

## Why build config isn't part of the identity

Adding "is this package's build script allowed?" to the identity was tried first. It gave 16 false hits. The setting says what should happen at the next install, not what happened to the copy on disk, and no package manager reliably records the latter:

| What was done                                                        | Result                                                                  | Seen in                      |
| -------------------------------------------------------------------- | ----------------------------------------------------------------------- | ---------------------------- |
| Same files, one machine installs with `--ignore-scripts`             | Same config and state; one copy is built, the other isn't               | npm, bun, yarn 4, pnpm 10    |
| The script is allowed after the first install, then `install` again  | The config says allowed, but the script never ran                       | npm, pnpm 10, pnpm 11        |
| A task runs after allowing the script and before the install         | The unbuilt result is stored as built                                   | npm, yarn 4                  |
| Installed with `--ignore-scripts`, then normally, then another `add` | `.modules.yaml` says "pending" both before and after the script has run | pnpm 12 isolated and hoisted |

This isn't far-fetched. A CI lint job that installs with `--ignore-scripts` and a test job that doesn't would share entries. The difference can be large: `esbuild/bin/esbuild` is a 10 MB program or a 9 KB script.

Hashing the touched files of these packages closes the gap, needs no per-manager config parsing, and concerns very few packages.

## What identities save

Third-party facts per task in the React app with pnpm, and their size as JSON:

| Task         | Hash every file | Identities     |
| ------------ | --------------- | -------------- |
| `vite build` | 3,057 (377 KB)  | 507 (66 KB)    |
| `tsc`        | 3,116 (281 KB)  | 1,298 (94 KB)  |
| Vitest       | 1,130 (127 KB)  | 583 (73 KB)    |
| ESLint       | 3,099 (526 KB)  | 1,118 (164 KB) |

Most of what remains are failed lookups between packages (rule 5). Time to check the facts of all four tasks, median of repeated runs on Linux:

|                       | Hash every file | Identities    |
| --------------------- | --------------- | ------------- |
| Page cache, 1 thread  | 28 to 37 ms     | 3 to 3.5 ms   |
| Page cache, 4 threads | 9 to 12 ms      | 1.2 to 1.5 ms |
| Cold disk, 1 thread   | 562 ms          | 83 to 86 ms   |
| Cold disk, 4 threads  | 283 to 289 ms   | 37 to 39 ms   |

The identity column includes reading and indexing the installed state, which happens once per run. For a large monorepo that is a few milliseconds: 2.5 ms for t3code's 1.1 MB lockfile. It doesn't include parsing each package's `package.json`.

## What is covered

### Layouts and settings in real projects

The [vite-task-usages](https://github.com/wan9chi/vite-task-usages) data doesn't record package managers, so they were looked up for 600 of its 1,967 repositories. Of the 382 with a readable `packageManager` field:

| pnpm 12 | pnpm 10 | pnpm 11 | pnpm 9 | bun | npm | yarn |
| ------- | ------- | ------- | ------ | --- | --- | ---- |
| 140     | 91      | 90      | 2      | 37  | 18  | 4    |

npm is probably under-counted, since its users set that field less often. Of about 4,500 `pnpm-workspace.yaml` files that mention `vite-plus`, about 600 set `patchedDependencies`, 83 the hoisted linker, 18 injected workspace packages, and 11 enable the global store. Patches can be numerous: t3code has 54.

### Known false misses

| Case                                                                              | Cost                                                                                                             |
| --------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------- |
| A touched package is upgraded, though the result stays the same                   | Per lockfile commit, 7.6% of tasks in t3code and 27.9% in vite-plus (modelled). Hashing the whole lockfile: 100% |
| Global store: something below a touched package changes, though it wasn't touched | At most 9.3% and 31.7% instead                                                                                   |
| The lockfile was changed, but not installed                                       | npm, bun and yarn 4: tasks that touch the changed packages, until the next install                               |
| Global store: another Node.js major version                                       | Packages with build scripts, and packages that depend on them, get new names                                     |
| `file:` tarball in npm's `linked` layout                                          | Never matches on another machine: the store directory's name depends on the project's location                   |
| Another operating system                                                          | See below                                                                                                        |
| A package linked from outside the workspace                                       | Matches only if it's at the same relative location                                                               |
| A tool's cache is the only thing in a `node_modules` folder, on one machine only  | Noticed by 3 of 4 tasks in the React app with npm. Same as today                                                 |
| yarn PnP                                                                          | Every lockfile change, and other machines unless `enableGlobalCache` is off                                      |
| The `hoist` setting differs between machines                                      | Full miss. The setting is normally in the repository                                                             |

**Across operating systems**, the rules go as far as the tools allow. For the same lockfile installed for macOS arm64, all third-party facts of the Linux `tsc` and ESLint runs held. For `vite build` and Vitest, 21 facts changed, all about packages that exist for one system only, such as `fsevents` and Rollup's native binary. The remote cache key contains the system and architecture, so nothing is shared today either way.

### What the rules knowingly ignore

Besides [edits to `node_modules`](#assumption-nobody-edits-node_modules), soundness has three exceptions. Without them, entries would rarely be shared between machines, or would miss after every install or build. All three exist today; the rules only extend the first to the global store.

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
| A missing `node_modules` equals one that holds no packages               | The npm misses under rule 5 | A script that checks `existsSync('node_modules')` replays `not installed` once the folder is there |
| `.vite` and `.cache` are left out of listings of a `node_modules` folder | The extra miss under rule 6 | A script that lists the caches in `node_modules` replays a list without the new one                |

### Not covered

- **Things the tracer can't see**, such as macOS system programs. Unchanged.
- **Downloads outside the workspace**, such as Playwright's browsers, and the version of Node.js. Unchanged.
- **Windows and macOS runs.** Everything here ran on Linux. `.cmd` and `.ps1` launchers and directory junctions follow the same rules, but haven't been tested.

## Results

In each case, one machine installs a workspace and runs a task. Then something changes, usually on a second machine with another home folder and path, and each scheme says whether the first entry still holds. The expected answer comes from running the task and comparing the installed files.

Each cell is _false hits / false misses_.

| Change                                                                                    | Cases | Today | Hash every file | These rules |
| ----------------------------------------------------------------------------------------- | ----- | ----- | --------------- | ----------- |
| **Workspace with real packages** (React, debug, esbuild, a `file:` package)               |       |       |                 |             |
| None, or an unrelated package added or upgraded                                           | 276   | 0 / 0 | 0 / 8           | 0 / 0       |
| Only the app and what it needs installed                                                  | 48    | 0 / 0 | 0 / 2           | 0 / 0       |
| A cache folder left in `node_modules`                                                     | 28    | 0 / 0 | 0 / 0           | 0 / 0       |
| Indirect dependency upgraded                                                              | 14    | 3 / 0 | 0 / 0           | 0 / 0       |
| Peer upgraded, dependant unchanged                                                        | 14    | 7 / 0 | 0 / 0           | 0 / 0       |
| Optional peer added by another workspace package                                          | 14    | 2 / 0 | 0 / 0           | 0 / 0       |
| `file:` folder edited                                                                     | 14    | 0 / 0 | 0 / 0           | 0 / 0       |
| Native tool upgraded                                                                      | 13    | 9 / 0 | 0 / 0           | 0 / 0       |
| Build script no longer allowed                                                            | 13    | 5 / 0 | 0 / 0           | 0 / 0       |
| **Workspace with one package of each kind** (patched, built, bundling, `file:`, URL, git) |       |       |                 |             |
| None                                                                                      | 96    | 0 / 1 | 0 / 3           | 0 / 1       |
| Patch changed or removed                                                                  | 178   | 0 / 2 | 0 / 6           | 0 / 2       |
| `file:` folder, `file:` tarball or URL tarball changed                                    | 288   | 0 / 3 | 0 / 7           | 0 / 3       |
| Registry version changed                                                                  | 96    | 0 / 1 | 0 / 3           | 0 / 1       |
| Build script not allowed, or installed with `--ignore-scripts`                            | 192   | 0 / 2 | 0 / 6           | 0 / 2       |
| Lockfile or patch file changed, not installed                                             | 178   | 0 / 2 | 0 / 6           | 0 / 8       |
| Task ran between a change and its install                                                 | 370   | 0 / 0 | 0 / 0           | 0 / 0       |
| Entry from a machine with a longer install history                                        | 281   | 0 / 3 | 0 / 9           | 0 / 3       |

Of the 20 false misses, 14 are the `file:` tarball in npm's `linked` layout and 6 are lockfiles that were changed but not installed.

"Hash every file" uses rules 3 to 8 with hashes in place of rules 1 and 2. Its extra false misses come from the folder names under rule 10, not from hashing.

Layouts: pnpm 10.34, 11.29 and 12.30 isolated; pnpm 12 hoisted and global store; pnpm 13.0 alpha; npm 12.2 default and linked; yarn 1.22; yarn 4.19 `node-modules` and `pnpm`; bun 1.5 isolated, hoisted and global store. PnP was checked by hand. Git dependencies weren't tested in yarn 4, or patches in yarn 1, which has none.

The small workspaces don't show everything. A React app with Vite, TypeScript, Vitest, ESLint and Tailwind was also compared between machines, with pnpm isolated and npm. All identities and links matched. What still missed is listed under rules 5 and 6.

## About the supplied data

- **The layout already carries over better than assumed.** With the same lockfile, package manager and settings, today's fingerprint held on a second machine for every third-party file in the React app, except in the npm case under rule 5. (`tsc` and Vitest still missed there, because they list the app's own folder and only the first machine had built `dist`.) What stops entries from being shared is narrower: name limits, cache folders, native programs, and dependency upgrades.
- **The fixtures can't show the worst bug.** Each is a single fresh install. Rule 4's false hits need a second install that leaves old copies behind.
- **`pnpm-install-variants/os_linux_x64` is identical to the macOS baseline**: the override had no effect. The `linux_x64_flag` and `win32_x64_flag` variants do differ.
- **The remote-cache simulation reads imports from source code** instead of tracing tasks. It shows that most tasks survive a lockfile commit (59.6% hits in t3code and 32.6% in void with per-task closures, against 0.2% and 0% for the whole lockfile), but can't rank fine-grained designs.
- **The upgrade costs here are modelled too**: the packages that the four traced tools touched, applied to 556 lockfile versions of t3code and 212 of vite-plus.

## Suggested order

1. **Rule 4.** It fixes false hits in the layout most users have, and doesn't depend on the rest.
2. **Rule 7**, which fixes the remaining false hits in npm, yarn 1 and bun.
3. **Rules 3, 8 and 10 together**, before pnpm 13 is released. The global store can't be tracked portably without all three.
4. **Rules 1, 2 and 9 together**, starting with pnpm. They make entries smaller and lookups faster, but fix no false hit on their own. Until a package manager is supported, rule 2 covers it.
5. **Rule 11**, if entries are ever shared between Windows and other systems.

Rules 5, 6 and 12 are today's behaviour. Rules 1 to 4 and 7 change what an entry holds, so they need a new cache schema version.
