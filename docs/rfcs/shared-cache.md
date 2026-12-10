# RFC: Sharing the task cache across pull requests and worktrees

## Summary

`vp run` looks a task up in two phases, in the local cache and in the remote cache:

1. A **weak fingerprint**, computed before the task runs, finds the **selectors** that earlier runs recorded: the paths the task read and the env names its tools asked for.
2. Each selector, applied to the current workspace, gives a **strong fingerprint**. A result stored under that fingerprint is a hit.

A result's key covers the content of every input, so the results of one task's different input states coexist. The client hashes two labels into its keys to keep runs apart:

- **Lineage** is the branch a run belongs to. It decides which selector lists the run reads and writes.
- **Trust class** is `protected` or `shared`. It decides whose results the run accepts.

| Goal                                      | Outcome                                                                                                                       |
| ----------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------- |
| A pull request writes to the remote cache | Its later pushes and the pull requests stacked on it reuse those results. Default-branch runs don't, unless config lets them. |
| Worktrees share the local cache           | One store per repository, holding the same records as the remote cache.                                                       |
| The server stays low-level                | It keeps its three endpoints and loses `secondary_key` and the `fallback` response. Keys remain opaque.                       |

Both caches start empty. The cache version goes up and nothing migrates.

## Motivation

- **A pull request can't reuse its own earlier runs.** The remote cache accepts writes from default-branch pushes. After each push to a pull request, the tasks it changed run again, even when its previous run built them from the same inputs ([vite-plus-remote-cache-cloudflare#16](https://github.com/voidzero-dev/vite-plus-remote-cache-cloudflare/issues/16)).
- **Pull request writes cost the default branch today.** A namespace can opt in to pull request uploads, and then their entries share keys with default-branch entries. A default-branch build can restore what unreviewed code produced, and pull request states fill each key's 8 slots ([vite-plus-remote-cache-cloudflare#42](https://github.com/voidzero-dev/vite-plus-remote-cache-cloudflare/issues/42)).
- **A stacked pull request gets nothing from the one below it.** Without the opt-in, the pull request below stores nothing. With it, the server still rejects the stacked one's writes, because its base isn't the registered branch.
- **Each worktree has its own local cache.** A new worktree runs every task again, though another worktree of the same repository ran them on the same files.

The four share a cause: a run can't reach the results of the work it builds on. This RFC gives the local cache and the remote cache one design for that.

## The cache today

|                 | Local cache                                                               | Remote cache                                            |
| --------------- | ------------------------------------------------------------------------- | ------------------------------------------------------- |
| Key             | Command, args, cwd, declared env values, `input` and `output` config      | The same fields with cache version, OS and architecture |
| Value           | Inferred inputs with their hashes, globbed input hashes, stdout, duration | The same, compressed, with the output archive as a blob |
| Entries per key | 1                                                                         | The newest 8, or up to 16                               |
| Lookup          | Check the entry's inputs against the workspace                            | Fetch every entry, check each, newest first             |
| Location        | `node_modules/.vite/task-cache` in each workspace                         | One namespace per project                               |

The key holds what `vp run` knows before the task starts. It learns which files a task reads after the task ran, so their hashes sit in the value, and a lookup has to fetch a value before it can tell whether it matches.

- **Slots hold input states.** A task whose inputs change with every merge reaches back 8 merges. Pull request writes would take the same slots.
- **The local cache holds one state per task.** A second run with other inputs replaces the entry and deletes its output archive. Two worktrees pointed at one folder with `VITE_CACHE_PATH` would evict each other.
- **A fetch returns every entry's full value.** The entries of one key share most of their paths. Their hashes differ.
- **Keys are whole structures.** The server's fallback returns a stored key for the client to compare, so the client sends keys undigested, up to 16 KiB each.

## Model

### Fingerprints

| Part               | Contents                                                                                                            | Known                           |
| ------------------ | ------------------------------------------------------------------------------------------------------------------- | ------------------------------- |
| Weak fingerprint   | Cache version, OS, architecture, command, args, cwd, declared env values, `input` and `output` config               | Before the run                  |
| Selector           | The paths the task read, listed or looked for, and the env names and env queries its tools asked for                | After the run                   |
| Observations       | For those paths: content hash, folder entries, or "missing". For those envs: values. Files matching the input globs | For any workspace, at any time  |
| Strong fingerprint | A digest of the weak fingerprint, the selector's digest, and the observations                                       | Once a candidate selector is in |

Today's post-run fingerprint stores a selector and its observations as one value. Stored apart, a selector from an earlier run tells the client which files to hash now, and the hashes give a key the client can look up.

- **A match is sound.** A result under a strong fingerprint came from a run that observed the same values at the same paths. A deterministic task in that state reads the same paths and writes the same outputs. Selectors include paths the task looked for and didn't find, and folders it listed, so a new file that would change the task's behaviour changes an observation.
- **Paths the task wrote and then read stay out.** A later run may find them missing, as on a clean checkout, and a digest can't express "equal or missing". The result records them, and the client checks them after it fetches the result, as it does today.
- **A task with no inferred inputs has the empty selector.** When `input` turns inference off and no tool reports an env, the client computes the strong fingerprint from the input globs and skips phase one.
- **Digests are 256 bits.** Keys live in a namespace many branches write to. File hashes stay at 64 bits. A false hit needs two versions of one file to collide while the task's other inputs match. A wider hash wouldn't guard against writers either: a writer can store a result under any key, and the trust class bounds what a `protected` run reads.

### Records

Each record's key is a digest of a domain tag, the cache version, the OS, the architecture, and the fields below. The server holds four kinds. The local store holds the first three, and its `last_runs` table stands in for the manifest:

| Record       | Key fields                      | Value                                                                                         |
| ------------ | ------------------------------- | --------------------------------------------------------------------------------------------- |
| Index entry  | Lineage, weak fingerprint       | A selector's digest and a timestamp. A key keeps its newest N entries.                        |
| Selector     | The selector's digest           | The compressed selector. It never changes, so a machine fetches it once.                      |
| Result       | Trust class, strong fingerprint | Observations, the checks for self-written paths, stdout, duration, origin. Blob: the archive. |
| Run manifest | Lineage                         | For each task of one run: its identity, readable weak-fingerprint fields, selector, result.   |

- **Index entries are a hint.** They answer "which path sets should I try?". A missing entry costs a hit. It can't produce a wrong one, because a result's key covers every observed value.
- **The client keeps index entries distinct.** It adds an entry when the list it fetched for its own lineage lacks the selector. A key's N slots then hold N path sets, which change less often than file contents do. A run whose files predate a task's last N path sets on its base misses that task once.
- **A result's origin says who produced it:** trust class, branch, commit, and CI run. `vp run -vv` can show it.
- **The run manifest is optional.** It serves [miss explanations](#miss-explanations-and-fallback-lookup).

### Lineage

A run's lineage is its branch. The run reads the index of its own branch, its base branch, and the default branch, in that order. It writes its own branch's index.

- **One list per branch.** A key keeps N entries. With one list for the repository, the selectors of twenty open pull requests would push out the default branch's, and a default-branch run with unchanged files would miss.
- **Branch names.** In CI the client takes them from the environment: the head and base branch of a pull request, the pushed branch, or the branch a merge queue targets. On a developer machine it reads the current and default branch from the repository's ref files, without running git. Config can override them.
- **Deep stacks.** A run that hits through a selector it found in another lineage adds that selector to its own. For pull requests C on B on A, B's run copies A's selectors, and C finds them in B's index.

### Trust class

| Run                                            | Writes results as | Accepts results from  |
| ---------------------------------------------- | ----------------- | --------------------- |
| Push to the default branch, or its merge queue | `protected`       | `protected`           |
| Pull request, or push to any branch            | `shared`          | `protected`, `shared` |
| Developer machine                              | `shared`, if any  | `protected`, `shared` |

- **By default, the default branch restores what the default branch built.** A release build takes no outputs from a pull request's job.
- **Pull requests see each other's results.** A match needs equal inputs, and the repository trusts its own branches. A stack of any depth finds results without knowing its chain.
- **A merge queue run counts as a push to the branch it targets.** GitHub's `merge_group` run builds the commit that becomes the branch's head. It writes `protected` results and uses that branch as its lineage, so the push after the merge hits them. A group that fails leaves results for a commit that never lands. A later run matches them when its inputs are the same.
- **Config can let `protected` runs accept `shared` results.** The option is off by default and changes what those runs read. They still write `protected`. The client reads it from the `vite.config.*` of the commit it runs, so a pull request can't turn it on for the default branch before its change merges. With it on, a default-branch run after a merge reuses the pull request's results when the merged files equal the ones the pull request built. A task whose selector changed in the pull request, by an added file for example, still runs once on the default branch: the new selector sits in the pull request's lineage, which the default branch doesn't read. The option also restores outputs from toolchains the fingerprint can't see.
- **The server doesn't enforce the class.** A client that follows this RFC writes `protected` results from default-branch pushes and merge queue runs alone. The class is a convention among writers the repository trusts. [Server changes](#server-changes) shows how two namespaces add enforcement without new server code.
- **Config can name more protected branches,** such as release branches.

### Differences from BuildXL

BuildXL's [two-phase lookup](https://github.com/microsoft/BuildXL/blob/main/Documentation/Wiki/Advanced-Features/Two-Phase-Cache-Lookup.md) uses the same split: weak fingerprint, path set, strong fingerprint. Its `GetSelectors` call returns pairs of a path set and a digest of the observations, one pair per stored state. The client compares digests on its side and asks for one result.

This design lists path sets without observation digests. The server keeps the newest N entries of a key, and a list with one entry per state would reach back N states, as the cache does today. The cost is one request per candidate selector that returns `404` when no result exists.

## Server API

```text
POST {endpoint}/fetch    { key: bytes }
  200  { entries: [{ value: bytes, blob_id: string | null }] }    newest first, at most N
  404

POST {endpoint}/store    multipart: metadata { key: bytes, value: bytes }, optional blob
  200

GET  {endpoint}/blob/{blob_id}
  200  raw bytes
```

- **Semantics.** A store adds an entry to its key. A key keeps its newest N entries, and each entry expires after the namespace's retention. Keys, values and blobs are opaque. N is a setting of the namespace, 8 by default on the reference server.
- **Changes from today.** `secondary_key` leaves both requests, and the `fallback` response leaves fetch. Keys shrink from up to 16 KiB to 32 bytes.
- **Server requirements.** An object store that lists a prefix newest first and expires objects can implement all three endpoints. It needs no second index and no transaction across keys.

## Client workflow

### Lookup

1. Compute the weak fingerprint and hash the files matching the input globs.
2. **Local store.** Read the index for the weak fingerprint. For each selector, hash its paths and compute the strong fingerprint. Read the result. On a match, check its origin against the run's trust class and check the self-written paths, then restore the outputs.
3. **Remote cache,** after a local miss, when the run reads it:
   - Fetch the index of each lineage, in parallel.
   - In parallel with those, probe the remote results for the strong fingerprints step 2 computed. A developer machine that pulled new commits hits here in one round trip.
   - Fetch the selectors the machine doesn't have, and compute their strong fingerprints.
   - Probe the results the run's trust class accepts, `protected` first.
   - On a match, check the self-written paths, download the blob, restore the outputs, and record the selector and the result in the local store.
4. With no match, run the task.

One run hashes a file once. Candidate selectors of a task overlap, and tasks share dependencies, so the client keeps a path-to-hash table for the run and invalidates the paths each task writes.

### After a task runs

- **Local store.** Record the selector, an index entry and the result, and name them as this worktree's last run of the task.
- **Remote cache,** when the run writes to it: store the result with its blob. Store the selector and an index entry when the run's own lineage lacks them.
- **After a remote hit** through another lineage's index: store an index entry in the run's own lineage.
- **At the end of the run:** store one run manifest.

A task that ran costs one store in the steady state, as today. Its first run in a lineage costs up to two more small ones.

### Walkthrough

`@acme/ui` has `build: tsdown`. The build reads `src/index.ts` and `src/button.tsx`.

| Run                                                  | Index read            | Result                                                       | Stored                                             |
| ---------------------------------------------------- | --------------------- | ------------------------------------------------------------ | -------------------------------------------------- |
| Push to `main`                                       | `main`: empty         | Miss, runs                                                   | Selector S1, index `main` → S1, `protected` result |
| PR `feat` edits `button.tsx`                         | `feat`, `main` → S1   | S1's fingerprint has no result. Miss, runs                   | Index `feat` → S1, `shared` result                 |
| `feat`, second push, edits `README.md`               | `feat` → S1           | Same fingerprint. Hit from `shared`                          | Nothing                                            |
| PR `feat-2` on `feat` adds `card.tsx` and imports it | `feat-2`, `feat` → S1 | `index.ts` changed. Miss, runs, and the run reads `card.tsx` | Selector S2, index `feat-2` → S2, `shared` result  |
| `feat-2`, a task that `feat` changed and it didn't   | `feat` → its selector | Hit from `feat`'s `shared` result                            | Index entry in `feat-2`                            |
| `feat` merges, push to `main`                        | `main` → S1           | No `protected` result for the merged files. Miss, runs       | `protected` result                                 |
| New worktree on `feat`, after a build in another one | Local index → S1      | Hit from the local store, no request                         | Nothing                                            |

With a merge queue, the queue's run does the build in the "`feat` merges" row, and the push to `main` hits its `protected` result. With `shared` results accepted, the push hits `feat`'s `shared` result when the merged files equal the ones `feat` built.

## Local cache

- **One store per repository, in the user's cache directory.** `vp` keeps one directory per project under its cache directory, `~/.cache/vite-plus` by default. It names the directory from the path of the repository's common git directory, which every worktree resolves to the same path. A workspace outside a git repository gets a directory named from its root. The task cache takes one subdirectory of the project's directory, and other tools can take their own, as Rolldown's cache may.
- **Nothing stays in the checkout.** `node_modules/.vite/task-cache` goes away. The store keeps each worktree's last run of each task, so a miss compares against the run the developer made in this checkout.
- **The same records.** Index entries, selectors and results, with one lineage. The local index has no N: entries leave when they pass the age limit.
- **Archives are immutable.** A second input state adds an archive and leaves the first. [Limits](#limits) says when the store removes them.
- **`VITE_CACHE_PATH` names the store's folder.** Worktrees that name the same folder share results.
- **A run that can't write the store runs without a local cache.** It prints one notice, executes its tasks, and still uses the remote cache. It saves no summary for `vp run --last-details`. `vp`'s other caches skip a failed write the same way.
- **Origin applies here too.** A `protected` run on a self-hosted runner skips local results whose origin is `shared`.

Records hold paths relative to the workspace root, as today, so one worktree's records fit another's. Outputs that embed absolute paths carry them into the other worktree. Remote hits from CI have the same limit.

### Layout

```text
<cache>/projects/<name>-<id>/        one project: a repository and its worktrees
├── CACHEDIR.TAG                     marks the directory as a cache for backup tools
├── project.json                     the repository's path; its mtime is the last use
├── task-cache/v<N>/                 the store
│   ├── cache.db                     SQLite: records, and each worktree's last run and summary
│   └── archives/<aa>/<result key>.tar.zst
└── rolldown/                        reserved for Rolldown's cache
```

- **`<cache>` is `vp`'s cache directory:** `~/.cache/vite-plus` on macOS and Linux, `%LOCALAPPDATA%\vite-plus\cache` on Windows. `XDG_CACHE_HOME` and `VP_HOME` move it, as they move the rest of `vp`'s files.
- **`<name>-<id>`** joins the repository's folder name and a digest of the path of its common git directory. The client finds that directory by reading `.git` and `commondir`, without running git. The workspaces of one repository share the project's directory, and a submodule is a project of its own. Moving the repository gives it a new directory.
- **The task runner takes `<cache>` from the program that embeds it.** `vp` passes its cache directory. An embedder that passes none keeps today's folder in the workspace.
- **`<N>` is the cache version.** Worktrees whose `vp` versions differ in it use separate folders and share nothing until both upgrade.
- **Backups.** The project's directory carries a `CACHEDIR.TAG`, and on macOS the attribute that keeps Time Machine from copying it.
- **Tracking ignores the store.** It sits outside the workspace, where file accesses aren't tracked. A store that `VITE_CACHE_PATH` puts inside the workspace keeps today's exclusion.
- **The store trusts every account that can write its folder.** A run uses any folder it can write and checks neither owner nor mode, as today. By default the folder sits in the user's home directory. Pointing `VITE_CACHE_PATH` or `XDG_CACHE_HOME` at a folder other accounts can write shares results with them.
- **`vp cache clean`** removes the project's `task-cache`, every version, and the folder that earlier versions left in `node_modules/.vite/task-cache`. It leaves the other subdirectories and other projects.
- **`vp cache dir`** prints the store's folder, the one `vp cache clean` removes. CI setups that persist the local cache between jobs take the path from it.

### Database

The store keeps its records in SQLite, as today. Archives stay files.

| Table            | Key                               | Value                                                             |
| ---------------- | --------------------------------- | ----------------------------------------------------------------- |
| `index_entries`  | Weak fingerprint, selector digest | Created and last-used times                                       |
| `selectors`      | Selector digest                   | The compressed selector                                           |
| `results`        | Trust class, strong fingerprint   | The result, created and last-used times                           |
| `last_runs`      | Worktree, task identity           | The run's weak-fingerprint fields, selector digest and result key |
| `last_summaries` | Worktree                          | The last run's summary, for `vp run --last-details`               |

- **`last_runs` points at records.** Worktrees on the same commit name the same selector and result, so the store holds their observations once. A miss explanation reads them through the row.
- **A worktree is named by its workspace root's path.** A repository that holds several workspaces keeps a last run for each.
- **WAL mode, as today.** A reader in one worktree doesn't wait for a writer in another. SQLite admits one writer at a time: a write transaction holds one task's records and never spans a task.
- **A writer waits up to 5 seconds for the lock,** as today. A write that times out is dropped, and a later run misses.
- **An archive lands before its result's row.** The run writes the archive under a temporary name, renames it, then inserts the row. Removal goes the other way: the row first, then the archive. A restore that finds its archive gone runs the task.
- **Last use.** A hit updates a record's last-use time when the stored time is over an hour old. The run writes those updates in one transaction at its end.
- **A database SQLite reports as damaged** is deleted with its archives. The run goes on with an empty store.

### Limits

| Limit         | Default                    | Applies to                                           |
| ------------- | -------------------------- | ---------------------------------------------------- |
| Record age    | 7 days since last use      | Index entries, selectors, results and their archives |
| Idle worktree | 30 days since its last run | Its rows in `last_runs` and `last_summaries`         |
| Idle project  | 30 days since any run      | The project's whole directory                        |

- **The age limit skips records that a `last_runs` row names.** A worktree hits its own last state however long ago it ran, as today, until the worktree itself counts as idle.
- **Trimming drops the rows of a worktree whose folder is gone,** without waiting for the idle limit.
- **A run trims at its end,** at most once a day per project. It claims the turn in the database, so two runs don't trim together.
- **That run also removes other projects' directories that pass the idle limit.** A deleted or moved repository leaves a directory that its own runs will never trim.
- **Trimming removes archives older than an hour that no row names.** A crash between the rename and the insert leaves them.
- **The record age matches the reference server's default retention.**

## Miss explanations and fallback lookup

### Fallback today

A store associates the task's identity, the `secondary_key`, with the key it stored. When a fetch finds no entry under its key, the server returns the last key stored for that task, and the client reports the difference: `cache miss: args changed`. The client never restores anything through a fallback.

The local cache keeps the same association, so a machine with history doesn't need the server's.

### Its cost

- **Protocol.** A second key in both requests and a tagged response with two shapes.
- **Key size.** The client must decode a returned key, so keys travel whole: up to 16 KiB, stored as the database's primary key.
- **Reference server.** An `associations` table with an index, count triggers and limits, an upsert in the publication trigger, a `UNION` in the fetch query, a cursor-driven cleanup of orphans, and operator flags for the limits.
- **Third-party servers.** A second index that updates with the store in one transaction and resolves only while its target has a live entry. A plain object store can't provide that.
- **Client.** A response variant, a key decoder, and a comparison path that the remote cache alone uses.

### The cost of removing it

- **Machines with local history:** nothing.
- **Cold machines** (CI, a fresh clone, after `vp cache clean`): a task whose command, env or config changed reports `no previous cache entry found`. The diagnosis that suffers is a CI task that misses on every run because a declared env changes each time.
- **With pull requests writing,** the association points at whichever branch stored last, so the comparison it offers would mislead more often than today.

Under this RFC a remote miss is a `404` on a strong fingerprint. No entry under the same key remains to compare with, so cold machines also lose file-level reasons such as `'src/button.tsx' modified`. The run manifest covers both losses.

### The run manifest

A run that writes to the remote cache stores one manifest at its end, keyed by lineage. The server keeps the newest N per lineage.

On a cold miss, the client fetches the manifests of its lineages once per run and takes the newest that lists the task. It compares weak-fingerprint fields first. When they match, it fetches that run's result and compares observations.

- **Cost:** one store per run, one fetch per lineage per run, and one fetch per miss whose weak-fingerprint fields match. That fetch adds one round trip to the three the lookup has made: index, selector and result.
- **Better baseline than fallback:** the last run of this branch, then its base, then the default branch.
- **On the task's path, up to 300 ms.** A task that misses both stores waits for its reason before it starts, and the inline line shows it, as on a cold machine today. A reason that arrives after the limit appears in the full summary alone (`--verbose` and `vp run --last-details`).

### Removing fallback without a breaking change

1. The client treats a `fallback` response as a miss and sends an empty `secondary_key`. The server then keeps one association row per namespace.
2. The server accepts requests without `secondary_key` and stops writing associations.
3. The server drops the table, and the client drops the field.

An older client against a newer server gets `exact` or `404`, both of which it handles. The cache version changes with this RFC, so old and new clients share no entries at any step.

## HTTP/2 and batching

A lookup makes more requests than today's fetch and download: an estimated 6 to 8 for a hit on a cold CI machine in a pull request, and 2 to 4 on a developer machine.

- **No batch endpoint.** Over one HTTP/2 connection, parallel small requests take one round trip, as a batch does. A batch would save request count on the server's bill. It would add partial failures and a framed response for every server to implement.
- **Reads on HTTP/2, blobs on their own connections.** The client moved to HTTP/1.1 in [vite-task#1016](https://github.com/voidzero-dev/vite-task/pull/1016), after a stalled upload on a shared HTTP/2 connection failed 28 fetches at once. Index, selector and result fetches are small and suit multiplexing. Blob uploads and downloads keep pooled HTTP/1.1 connections.
- **A batch fetch can come later** as an optional endpoint. A client falls back to single fetches on `404`.

## Server changes

| Change                                                              | Needed for                                              |
| ------------------------------------------------------------------- | ------------------------------------------------------- |
| None to the endpoints                                               | The model: keys and values are opaque already           |
| Accept pull requests from the same repository whatever their base   | Stacked pull requests writing                           |
| Accept `merge_group` runs whose queue targets the registered branch | Merge queue runs writing `protected` results            |
| Operators turn on pull request uploads and raise the entry limit    | Pull requests writing. A key now holds one input state. |
| Make `secondary_key` optional, then remove associations             | Removing fallback                                       |

The two acceptance rules are code changes to the write policy. For `merge_group`, the server checks the token's `event_name` and that `ref` is a queue branch of the registered branch (`refs/heads/gh-readonly-queue/<branch>/*`).

**Two namespaces, optional.** A deployment can register one namespace for `protected` records, with pull request uploads off, and one for `shared` records, with them on. A `shared` run reads both. A `protected` run reads its own, unless config lets it accept `shared` results. Each writes to the one its trust class names. The write policy then rejects a pull request's attempt to write a `protected` result, and the `shared` namespace gets its own retention and byte budget. Each namespace holds the selectors its index entries point to.

## Compatibility

Every key carries the cache version, so old and new clients share no entries and nothing migrates. The endpoints keep their shape, so each pairing of client and server works:

|            | Old server                                                              | New server                                                          |
| ---------- | ----------------------------------------------------------------------- | ------------------------------------------------------------------- |
| Old client | Today                                                                   | Hits as today. A cold miss loses the reason that fallback supplied. |
| New client | Works. Stacked pull requests and merge queue runs read and can't write. | This RFC                                                            |

- **The default branch upgrades before pull request uploads turn on.** An old client has no trust class. Its default-branch build would restore what a pull request stored, the problem in [vite-plus-remote-cache-cloudflare#42](https://github.com/voidzero-dev/vite-plus-remote-cache-cloudflare/issues/42).
- **The server keeps its 16 KiB key limit while old clients remain.** New keys are 32 bytes. Old clients send whole keys.
- **The client drops `secondary_key` at its first cache version bump after the reference server accepts requests without it,** step 2 of [removing fallback](#removing-fallback-without-a-breaking-change). Until then it sends the field empty, which today's reference server accepts. That server answers `400` to a request that lacks the field, so other servers take that release as their deadline.

## Changes to existing behaviour

- The cache version goes up. Local and remote caches start empty.
- Results move from each workspace's `node_modules/.vite/task-cache` to one store per repository in the user's cache directory. `vp cache clean` clears it for every worktree, and removing `node_modules` no longer does.
- A run that can't write the user's cache directory runs without a local cache and prints a notice. Today the cache sits in the workspace, which such a run can write.
- Running `vp run` in a second worktree hits results the first worktree produced.
- A local miss no longer deletes the previous state's result.
- On a cold machine, a miss's reason comes from the run manifest. The task waits up to 300 ms for it, and a later reason appears in the full summary alone.
- A default-branch run after a merge still runs the tasks the pull request changed, unless a merge queue built that commit or config lets `protected` runs accept `shared` results.

## Costs and risks

- **A miss hashes more.** Today validation stops at the first changed file. A strong fingerprint needs every path of every candidate selector. The per-run hash table lets the post-run fingerprint reuse those hashes, so the expected net cost is small. Nobody has measured it.
- **Storage grows with input states.** Each state of each task that a pull request runs adds a result. Operators tune retention and limits, or give `shared` records their own namespace.
- **Expiry can cause a miss.** The server doesn't extend retention on reads, so an index entry can expire before the results it leads to. The client stores a fresh index entry and selector when the newest one is older than half the retention.
- **Small stores are costly on the reference server.** A store reserves about 10 MiB whatever its size ([vite-plus-remote-cache-cloudflare#48](https://github.com/voidzero-dev/vite-plus-remote-cache-cloudflare/issues/48)), and an isolate admits two at a time.
- **The fingerprint misses the toolchain.** A program outside the workspace enters the weak fingerprint by name, and reads outside the workspace aren't tracked. A pull request that changes the Node.js version in its workflow produces results under the same fingerprints. `protected` runs don't read them by default. Other pull requests do.
- **One database serves every worktree of a repository.** SQLite can't use WAL mode on a network file system. A user whose home directory sits on one moves the store with `XDG_CACHE_HOME` or `VITE_CACHE_PATH`. A damaged database costs the whole store: the run deletes it and starts empty.
- **A run that can't write the user's cache directory loses its local cache.** A sandbox that keeps the home directory read-only is the common case. Each run there executes its tasks unless the remote cache has them. Letting the sandbox write `<cache>/projects` restores the local cache.
- **The local store has no size limit.** Age alone bounds it, at a week of runs across every worktree. `vp cache clean` empties it sooner.

## Alternatives considered

- **More entries per key.** It keeps one request per lookup. Slots still hold input states, so reach stays at N states for the whole repository.
- **Per-pull-request scopes on the server** ([vite-plus-remote-cache-cloudflare#16](https://github.com/voidzero-dev/vite-plus-remote-cache-cloudflare/issues/16)). The server would route scopes, merge them on fetch, and expire them. Lineage and trust class give the same separation from the client, and the local cache gains nothing from server scopes.
- **Index entries that embed the selector.** One round trip fewer on a cold machine. Each lookup would download N selectors per lineage, most of them duplicates the machine has.
- **Lineage from commit ancestry.** It matches "the work a run builds on" better than branch names do. CI checkouts are shallow by default, so the client can't walk history there.
- **No trust class.** The default branch would reuse a merged pull request's results. It would also restore outputs from unreviewed code and from toolchains the fingerprint can't see. A repository that accepts that trade turns on the option in [Trust class](#trust-class).
- **The store inside the repository.** Under the common git directory, the store would live and die with the repository, and none of the build tools we surveyed keeps its cache there. Under the main worktree's `node_modules/.vite`, as [Turborepo](https://turborepo.dev/docs/crafting-your-repository/caching) does with `.turbo/cache`, a bare repository has no place for it. [Nx](https://nx.dev/docs/kb/change-cache-location) keeps one directory per workspace under the user's home, and this RFC does the same.
- **A fallback to the workspace when the cache directory can't be written.** Nx falls back to the checkout's own folder. A sandboxed run would keep its local cache, and the client would keep two locations and the rules to pick between them. `vp`'s other caches skip a failed write, and the task cache does the same.
- **A lineage that carries a merged pull request's selectors to the default branch.** Pull requests could write a second index entry to a lineage their target reads, or every run could index by the hash of its git tree. Either adds an index request to every task of every run, to save one run of the tasks whose selector changed, and only where `shared` results are accepted. A merge queue gives the same hit without it.
- **Wider file hashes.** 128 bits would add 8 bytes per observed path to every result, and a cryptographic hash would also slow each lookup. Nx and Turborepo key whole tasks by 64-bit hashes.
