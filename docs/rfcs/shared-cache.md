# RFC: Sharing the task cache across pull requests and worktrees

## Summary

`vp run` looks a task up in two phases, in the local cache and in the remote cache:

1. A **weak fingerprint**, computed before the task runs, finds the **selectors** that earlier runs recorded: the paths the task read.
2. Each selector, applied to the current workspace, gives a **strong fingerprint**. A result stored under that fingerprint is a hit.

A task that names its inputs has no selector to find: one fetch finds its result, as today.

A result's key covers the content of every file the task depends on, so the results of one task's different input states coexist. One label keeps runs apart in the remote cache:

- **Lineage** is the branch a run belongs to. Every key the run writes to the remote cache, except a selector's, ends in it: `<digest>/main`, `<digest>/feat`. A run reads the keys of its own branch, its base branch and the default branch, and writes those of its own branch. A fetch takes several keys, so one request reads a record under every lineage the run reads.

The runs that write to the remote cache are trusted: pushes and pull requests from the repository's own branches. The lineage guards against accidents, not against a writer who means harm. A run of the default branch looks up keys that end in `/main` alone, so a pull request that builds the same inputs with another toolchain can't replace what the default branch restores.

| Goal                                      | Outcome                                                                                                                                                          |
| ----------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| A pull request writes to the remote cache | Its later pushes and the pull requests stacked on it reuse those results. Other pull requests and default-branch runs don't look them up.                        |
| Worktrees share the local cache           | One store per repository, shared by every worktree and every branch on the machine.                                                                              |
| The server stays low-level                | It keeps its three endpoints and loses `secondary_key` and the `fallback` response. Keys remain opaque. A fetch names several keys and gets the entries of each. |

Both caches start empty. The cache version goes up and nothing migrates.

## Motivation

- **A pull request can't reuse its own earlier runs.** The remote cache accepts writes from default-branch pushes. After each push to a pull request, the tasks it changed run again, even when its previous run built them from the same inputs ([vite-plus-remote-cache-cloudflare#16](https://github.com/voidzero-dev/vite-plus-remote-cache-cloudflare/issues/16)).
- **Pull request writes cost the default branch today.** A namespace can opt in to pull request uploads, and then their entries share keys with default-branch entries. A default-branch build can restore what a pull request built, with the pull request's toolchain, and pull request states fill each key's 8 slots ([vite-plus-remote-cache-cloudflare#42](https://github.com/voidzero-dev/vite-plus-remote-cache-cloudflare/issues/42)).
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

| Part                | Contents                                                                                                                                                                       | Known                           |
| ------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | ------------------------------- |
| Weak fingerprint    | Cache version, OS, architecture, command, args, cwd, declared env values, `input` and `output` config                                                                          | Before the run                  |
| Pre-run fingerprint | The weak fingerprint, and the files matching the input globs with their hashes                                                                                                 | Before the run                  |
| Selector            | The paths the task read, listed or looked for                                                                                                                                  | After the run                   |
| Observations        | For those paths: content hash, folder entries, or "missing"                                                                                                                    | For any workspace, at any time  |
| Strong fingerprint  | A digest of the pre-run fingerprint, the selector's digest, and the observations                                                                                               | Once a candidate selector is in |
| Checks              | The envs the task's tools asked for, with their values. The paths the task wrote and then read. The files of a failed run that the run left in place. The state files of a run | After the run                   |

Today's post-run fingerprint stores a selector and its observations as one value. Stored apart, a selector from an earlier run tells the client which files to hash now, and the hashes give a key the client can look up. The weak fingerprint keys the index, and the strong fingerprint keys a result. A result carries its checks, and the client compares them after it fetches the result.

- **A match is sound.** A result under a strong fingerprint came from a run that found the same files under the input globs and observed the same values at the same paths. Its checks hold the envs that run's tools got, and a lookup takes the result when the current env gives the same. A deterministic task in that state reads the same paths and writes the same outputs. Selectors include paths the task looked for and didn't find, and folders it listed, so a new file that would change the task's behaviour changes an observation.
- **The pre-run fingerprint is everything `vp run` knows before the task starts:** the task's config and the content of the files it names as inputs. Every result's key derives from it.
- **The index is keyed by the weak fingerprint, without file content.** A task can name input globs and keep inference on, with `{ auto: true }`. Keyed by the pre-run fingerprint, its index would start an empty list with each edit of a matched file. Every input state would store an index entry, and a run would find a path set through the default branch's list only while both had the same files.
- **Paths the task wrote and then read stay out.** A later run may find them missing, as on a clean checkout, and a digest can't express "equal or missing". The result records them, and the client checks them after it fetches the result, as it does today.
- **Envs that tools ask for stay out too.** A tool asks the runner for an env by name or by pattern, as Vite does for `NODE_ENV` and every `VITE_*`, and the names are known after the run. The result records the names, the patterns and the values the run got. The client compares them with the current env after it fetches the result, as it does today. A key keeps its newest N entries, so N env states of one file state coexist, and a lookup takes the first entry that matches. An env named in the task's `env` config is part of the weak fingerprint. [Alternatives considered](#alternatives-considered) has the cost of listing these envs in the selector.
- **Files that a failed run left are a check too.** A successful run can leave in place a file that an earlier failed run of its configuration wrote. The result lists such files with their content, and the client takes the result only where they are there unchanged. [Restoring outputs](#restoring-outputs) has the reason.
- **So are the state files of a run.** A file that a run read and wrote may carry state from one run to the next, as a compiler's build info does. The result lists such files with their content. Where the runner can't tell that the result holds everything the state stands for, the client takes the result only next to those files, unchanged, whatever the task's `input` config leaves out. [Restoring outputs](#restoring-outputs) has the rules.
- **A task without inference has the empty selector.** `input` without `{ auto: true }` turns inference off, and the task then has no paths to list. Its strong fingerprint follows from the pre-run fingerprint. The client reads no index for it and stores none, and one fetch finds its result, on any branch.
- **Digests are 256 bits.** Keys live in a namespace many branches write to. File hashes stay at 64 bits. A false hit needs two versions of one file to collide while the task's other inputs match. A wider hash wouldn't guard against writers either: a writer can store a result under any key ([Security model](#security-model)).

### Records

Each record's key is bytes: the hex digest of a domain tag, the cache version, the OS, the architecture and the key fields below, then a slash and the writer's [lineage](#lineage) for every record but a selector. The server holds four kinds. The local store holds the first three, keyed without a lineage, and its `last_runs` table stands in for the manifest:

| Record       | Key fields                        | Value                                                                                                                   |
| ------------ | --------------------------------- | ----------------------------------------------------------------------------------------------------------------------- |
| Index entry  | Weak fingerprint, then lineage    | A selector's digest, a timestamp, and the selector when it is small. A key keeps its newest N entries.                  |
| Selector     | The selector's digest, no lineage | A compressed selector too large for an index entry. It never changes, so a machine fetches it once.                     |
| Result       | Strong fingerprint, then lineage  | Observations, the checks, what the run did to other configurations' files, stdout, duration, origin. Blob: the archive. |
| Run manifest | Lineage                           | For each task of one run: its identity, readable weak-fingerprint fields, pre-run fingerprint, selector, result.        |

A result of the default branch has the key `<strong fingerprint>/main`, and the same result built by pull request `feat` has `<strong fingerprint>/feat`. A selector carries no lineage: the client checks it against the digest its key names, so a selector from any branch is the selector it asked for.

- **Index entries are a hint.** They answer "which path sets should I try?". A missing entry costs a hit. It can't produce a wrong one: a result's key covers what every path holds, and the client checks the envs of the result it fetched.
- **An index entry carries a small selector.** A selector of at most 2 KiB compressed, about 250 paths, goes into each index entry that lists it and has no record of its own. A lookup has the selector as soon as it has the list, and a new path set costs one small store. A larger selector keeps its own record, because a lookup downloads its lists on every run, with the selectors the machine already holds: at 2 KiB a list of N entries stays under 16 KiB for each lineage. Compressed, a selector takes 6 to 10 bytes per path. In this repository `oxlint`, `vitest run` and `vite build` read 37, 75 and 81 paths in a package of three files, which gives 370, 659 and 691 bytes, and `tsc --noEmit` reads 2,116 paths, which gives 13.4 KB. The client checks a carried selector against the digest its entry names, as it checks a fetched one. The bound is the writer's: a reader takes a carried selector of any size, so a later client can move the bound.
- **The local store keeps the list of files that matched the input globs.** A local result lists them with their hashes, so a miss names the file that changed. A remote result leaves the list out. It would add about 19 bytes after compression for every file a glob matches, whether the task reads the file or not: 101 KB for a glob that matches 5,469 files. A remote hit fills the list in from the workspace, whose files equal the ones the result came from.
- **The client keeps index entries distinct.** It adds an entry to its own lineage when neither that lineage's list nor the default branch's has the selector, or when a lookup of those lists wouldn't reach it. A selector that the base's list alone holds is a candidate for the lookup, and a run that uses it stores its own entry: the runs stacked on this one read this lineage and not its base. Every run reads the default branch's list, so a copy of an entry there would serve no reader. A key's N slots then hold N path sets, which change less often than file contents do. A run whose files predate a task's last N path sets on its base misses that task once.
- **A result's origin says who produced it:** branch, commit, and CI run, as the writer's client states them. The local store keeps it with the result, and `vp run -vv` doesn't print it.
- **The run manifest is optional.** It serves [miss explanations](#miss-explanations-and-fallback-lookup).

### Lineage

A run's lineage is its branch, and every key it writes to the remote cache ends in it. The run reads the keys of its own branch, its base branch, and the default branch, in that order, and writes those of its own branch. The local store keeps no lineage ([Local cache](#local-cache)).

| Run                  | Writes to the remote cache | Reads, in this order            |
| -------------------- | -------------------------- | ------------------------------- |
| Push to a branch     | `/<branch>`                | `/<branch>`, `/main`            |
| Pull request         | `/<head>`                  | `/<head>`, `/<base>`, `/main`   |
| A run with no branch | Nothing                    | `/main`                         |
| A developer machine  | Nothing                    | `/<branch>`, `/<base>`, `/main` |

`main` stands for the default branch. A run whose branch or base is the default branch reads it once. A store that the server's write policy refuses ([Server changes](#server-changes)) gets `403`, and the run stores nothing more in the remote cache.

- **One lineage per branch.** A key keeps N entries. With one lineage for the repository, the selectors and results of twenty open pull requests would push out the default branch's, and a default-branch run with unchanged files would miss.
- **The default branch reads its own keys.** A push to `main` looks up keys that end in `/main`. Nothing a pull request stores ends in it, so its results never reach a default-branch build, whatever toolchain made them ([Security model](#security-model)).
- **A key is a digest, a slash and the branch.** The digest has a fixed length, so everything after the first slash is the branch, slashes included: `<digest>/feat/login`. A selector's key is the digest alone.
- **The branch comes from the environment, then from the repository.** The client looks in this order:
  1. The variables of a CI system it knows: the head and base branch of a pull request or merge request, or the pushed branch. GitHub Actions sets `GITHUB_HEAD_REF`, `GITHUB_BASE_REF` and `GITHUB_REF_NAME`, GitLab CI `CI_MERGE_REQUEST_SOURCE_BRANCH_NAME`, `CI_MERGE_REQUEST_TARGET_BRANCH_NAME` and `CI_COMMIT_BRANCH`, and the client keeps such a table for the CI systems it supports. A `pull_request_target` run takes its pull request's head and base, like a `pull_request` run, though its job runs on the base branch's ref.
  2. `VP_CACHE_BRANCH`, for a CI system the table doesn't know.
  3. The repository's `HEAD`, read from its files without running git. A detached `HEAD` gives no branch.
- **A branch from `HEAD` reads and doesn't write on CI.** A CI checkout may name a branch other than the one it builds: a script that checks out `main` and merges a pull request into it would store the pull request's build under `/main`. So when `CI` is set and no known CI system or `VP_CACHE_BRANCH` gave the branch, the run reads the lineages of its `HEAD` branch and stores nothing in the remote cache. A developer machine stores nothing in the remote cache either way.
- **The default branch comes from the same places:** the CI system's variables, or the repository's `refs/remotes/origin/HEAD`, and `main` when neither names one.
- **A developer machine takes its base from `gh stack`.** Without a base, a worktree on C, stacked on B, reads C's and the default branch's keys and none of B's. [`gh stack`](https://github.com/github/gh-stack) records its stacks in a JSON file named `gh-stack`. A stack names its trunk and lists its branches from bottom to top. A branch's base is the nearest branch below it whose pull request hasn't merged, or the trunk when there is none. An entry's `base` field holds a commit, so the order gives the name. Since 0.2.0 `gh stack` keeps one file in the common git directory, which every worktree shares. Earlier versions kept one in each worktree's git directory. The client reads the worktree's file, then the shared one, then the other worktrees' in the order of their names, and takes the first that lists the run's branch. It reads them without running git or `gh`, as it reads the ref files. A missing file, one that doesn't parse, or a `schemaVersion` other than 1 lists no branch, and a branch that no file lists has no base. A CI run doesn't read them: its CI system names the base. A stale record names a branch the run no longer builds on. The run then reads one lineage more and takes what that branch's pull request stored, under the keys its own inputs give.
- **Deep stacks.** A run that hits a result under its base's lineage stores it again under its own ([Copying results](#copying-results)), and adds the selector to its own index when the default branch's index doesn't list it. For pull requests C on B on A, B's run copies the results that A changed, and C finds them under B's lineage.
- **Merge queues get nothing of their own.** A `merge_group` run is a run of its queue branch, and the server refuses stores from merge queue runs. It reads `/main` and stores nothing, and the push that follows the merge runs the tasks the merged pull request changed.
- **The server doesn't read lineage.** Keys are opaque to it. The client is the one that keeps to its own lineage.

### Security model

The design trusts every run that can write to the remote cache, and keeps their results apart against accidents.

- **Writers are trusted.** On the reference server those are pushes to the repository's branches and, where a namespace turns them on, pull requests from its own branches. A pull request's job holds a token that stores under any key, one that ends in `/main` included, and its code and dependencies run before anyone reviewed them. The server doesn't stop such a store, and nothing in this design detects it. A repository that doesn't trust every branch's CI with the default branch's builds keeps pull request uploads off, the server's setting today.
- **The lineage stops accidental overwrites.** An unmodified client writes under its own lineage alone. A pull request that upgrades Node.js in its workflow, changes a tool outside the workspace, or runs on a misconfigured runner builds results under the same strong fingerprints as the default branch, since the fingerprint doesn't see those, and stores them under `/<head>`. A default-branch run reads `/main` alone, so it never restores them. Neither do unrelated pull requests: a run reads its own branch, its base and the default branch.
- **Blobs are shared across lineages, and the client checks them.** A result names its archive by the archive's SHA-256, and a blob is stored under that name ([Server API](#server-api)). A pull request can replace the blob that a default-branch result names, but the client takes only bytes whose hash equals the one its result records. A default-branch build gets the archive that a default-branch run made.
- **The client derives its lineage from the event, not from the ref alone.** A `pull_request_target` job runs on the base branch's ref and often builds the pull request's code, so its lineage is the pull request's head. A branch read from `HEAD` on CI doesn't write ([Lineage](#lineage)).
- **A pull request from a fork reads and doesn't store.** GitHub gives its job no token, and the reference server serves reads without one.
- **Reads are open, as today.** Lineage decides which keys a run looks up. It doesn't limit who can read them.

### Copying results

A run that restores a result under its base's lineage stores that result again under its own: the value as fetched, and the blob's name without its bytes. A pull request C stacked on B then finds under `/B` what B restored from A, so each run reads one base and a stack of any depth still hits.

- **A hit under the default branch's lineage or the run's own copies nothing.** Every run reads the default branch's keys, and its own keys hold the result already.
- **A run copies what it fetched.** A hit from the local store reads no remote record and stores none.
- **A copy uploads no archive.** Its store names the blob that the result names and sends no bytes. When the server no longer holds the blob, it answers `404`, and the client drops the copy. Against a version 1 server, which takes no such store, the client copies nothing.

### Differences from BuildXL

BuildXL's [two-phase lookup](https://github.com/microsoft/BuildXL/blob/main/Documentation/Wiki/Advanced-Features/Two-Phase-Cache-Lookup.md) uses the same split: weak fingerprint, path set, strong fingerprint. Its `GetSelectors` call returns pairs of a path set and a digest of the observations, one pair per stored state. The client compares digests on its side and asks for one result.

This design lists path sets without observation digests. The server keeps the newest N entries of a key, and a list with one entry per state would reach back N states, as the cache does today. The cost is a key for each candidate selector and lineage in the lookup's fetch, most of which hold no entry.

BuildXL's weak fingerprint covers a step's declared input files with their contents, and it keys the selector lists. Here the pre-run fingerprint covers them, and the weak fingerprint, which keys the lists, leaves file content out. A list then holds a task's path sets across its input states.

## Server API

```text
POST {endpoint}/fetch
  request   { keys: [bytes] }                        1 or more keys, the ones the client wants most first
  200       { results: [{ key: bytes, entries: [{ value: bytes, blob: string | null }] }] }
            one item for each key read that holds entries, in the order of `keys`;
            entries newest first, at most N each
  404       no key read holds an entry

POST {endpoint}/store
  request   multipart: metadata { key: bytes, value: bytes, blob?: string }, optional blob bytes
  200       stored; with bytes, the blob under `blob` is written or replaced
  403       the write policy refuses the writer
  404       `blob` named without bytes, and the server holds no such blob

GET  {endpoint}/blob/{blob}
  200       raw bytes
  404       gone or unknown

Every request and response:  VP-Remote-Cache-Protocol: 2
```

- **Keys.** A key is bytes that the server never parses. The client writes a selector's key as the 64 hex digits of a digest, and every other key as the digest, a slash and a branch ([Lineage](#lineage)), in UTF-8. The client refuses a branch whose key would pass 1 KiB.
- **Semantics.** A store adds an entry to its key. The server keeps at most N entries of a key and drops the others, N being a setting of the namespace, 8 by default on the reference server. Keys, values and blobs are opaque.
- **Records can disappear at any time.** The server drops entries and blobs by its own policy ([Server changes](#server-changes)), and the client treats a missing entry or blob as a miss. The client can't ask for N or for that policy, and no config names them.
- **A fetch names several keys.** A lookup reads one record under each lineage the run reads, and the candidates of several selectors, in one request. The server answers for every key it reads or fails the whole request: a fetch that can't read one key answers with an error status, and the client treats the request as a miss for each of its keys, after its retries. A key with no entries has no item in `results`, and a fetch whose keys read hold none answers `404`.
- **The server may stop reading keys early.** It reads the keys in the order of `keys`, always reads the first, and may stop once its answer reaches a budget of its own, in bytes, entries or keys. A key it didn't read gets no item, so the client takes it as a miss, as it takes a key that holds no entries. The answer doesn't say where the server stopped, and the client doesn't send the rest again. The client lists a fetch's keys in the order it tries their entries ([Lookup](#lookup)), so a budget cuts the ones it would reach last.
- **The client checks the answer.** It keeps an item only if its `key` is one the fetch named, and reads the items in the order of `keys`.
- **Blobs have names that the client chooses.** A store with bytes writes them under the name in `blob`, and replaces what the server held under that name. The server neither computes nor checks the name. The client names an archive `sha256-` and the hex SHA-256 of its bytes, so the same archive gets one name and the server holds it once, whichever key's entries name it. A store that names a blob and sends no bytes adds an entry that names the blob the server holds, and gets `404` when it holds none. A [copy](#copying-results) stores that way.
- **The client checks every blob.** A result records the SHA-256 of its archive. The client compares a downloaded blob with it before unpacking, and a blob that differs is a miss: the task runs, and its store replaces the blob. A blob that a bug or a cut-off upload damaged costs the results that name it one run each, and the next store mends it.
- **Changes from today.** `secondary_key` leaves both requests, and the `fallback` response leaves fetch. Fetch takes `keys` in place of `key`, and answers with `results`, an item for each key, in place of `kind` and `entries`. Keys shrink from up to 16 KiB to a digest and a branch. Blobs get names that the client chooses, and a store can name a blob without sending it. Every request and every response gains the `VP-Remote-Cache-Protocol` header.
- **A version 2 server answers a version 1 fetch in version 1's shape.** A fetch with `key` and no `keys` gets `{ kind: "exact", entries }` or `404`, as today.
- **Protocol version.** The server states the version of this API that it implements, an integer, in `VP-Remote-Cache-Protocol`. This RFC is version 2: these endpoints, with several keys per fetch, named blobs, and the write policy of [Server changes](#server-changes). A server that sends no header is version 1, today's. A later change to the API raises the number.
- **The client states its version too,** in the same header on every request, `GET /blob` included, whatever shape the request body has. A request without it comes from a client of version 1. A server can use it to answer each client in a shape that client reads, and to see which versions still call before it drops one. The client sets the value, so the server never grants or refuses access by it. Config can't set the header.
- **Fields a peer doesn't know.** From version 2 on, a server ignores the request fields it doesn't know, in a fetch and in a store's metadata, and a client ignores the response fields it doesn't know. A later version adds a field without a refused request on either side. Each new field comes with a new version number, so the version in a response says which fields the server acted on: a client that sent a later version's field reads the answer by the rules of the version the server states. A new field is designed so that an answer without it is the cautious one.
- **A version 1 server gets version 1 requests.** The client sends a version 2 request first. When the answer is `400` without `VP-Remote-Cache-Protocol`, it sends the request again in version 1's shape: one fetch per key, each with `key` and an empty `secondary_key`. An answer to that without the header says the server is version 1, and the client keeps that shape for the rest of the run. The first fetch to an endpoint goes alone and the others follow its answer, so a run spends one request on finding out. A store that names a blob without its bytes has no version 1 shape: the client sends it to a version 2 server alone.
- **Server requirements.** An object store that lists a prefix newest first can implement all three endpoints, with one prefix per key and one object per blob name. It needs no second index and no transaction across keys. A server that can't track use expires records by age.

## Client workflow

### Lookup

1. Compute the weak fingerprint, hash the files matching the input globs, and derive the pre-run fingerprint.
2. **Local store.** Read the index for the weak fingerprint. For each selector, hash its paths and compute the strong fingerprint. Read its results, and take the first whose checks pass and that fits the files in the worktree: the envs its tools asked for have the recorded values, the self-written paths are unchanged, and [Restoring outputs](#restoring-outputs) gives no reason to run the task. Then restore the outputs.
3. **Remote cache,** after a local miss, when the run reads it:
   - Fetch the index under every lineage the run reads, in one request.
   - In parallel with it, probe the remote results for the strong fingerprints step 2 computed: one request that names each of them under each lineage. A developer machine that pulled new commits hits here in one round trip.
   - Take the selectors the machine doesn't have from the index entries that carry them, fetch the others in one request, and compute their strong fingerprints.
   - Probe the results: one request that names each new strong fingerprint under each lineage the run reads, the candidates in the order of their turns and each one's lineages in the order of [Lineage](#lineage).
   - Take the first entry, in that order, whose checks pass, and compare it with the files in the worktree as step 2 does. The entry names the files of its archive, so the comparison needs no download: when the entry doesn't fit, the task runs and the blob stays on the server. Otherwise download the blob, check its hash against the one the result records, restore the outputs, and record the selector and the result in the local store. A blob that is gone or whose hash differs makes the entry a miss.
4. With no match, run the task.

A task without inference reads no index in either store. Its one candidate is the empty selector, so step 3 is one fetch that names its strong fingerprint under each lineage, hit or miss.

A lookup tries at most N selectors in each store. In the local store those are the selector of this worktree's last run of the task and the most recently used. In the remote cache the lineages take turns, the run's own first, then its base, then the default branch, and each gives its newest selector that isn't a candidate yet. A branch's own selectors keep their turns however many newer ones the default branch lists. A cold miss makes at most 4 fetches: the index, the selectors that no index entry carries, and two probes, one for the selectors the machine holds and one for the ones the remote cache gave it. A probe names at most 3N keys.

One lookup hashes a file once. Candidate selectors of a task overlap, so the lookup keeps a path-to-hash table. The table starts with the files that matched the input globs, which the pre-run fingerprint hashed. The checks of each candidate result and the reason for a miss read the same table. It ends with the lookup: the task may write a path it read, and so may the tasks that run next to it, so the fingerprint after the run hashes its inputs again, as today.

### After a task runs

- **Local store.** Record the selector, an index entry and the result, with the files that matched the input globs, and name them as this worktree's last run of the task.
- **Remote cache,** when the run writes to it: store the result under the run's lineage, with its archive under the archive's hash. Store an index entry in the run's own lineage when neither that lineage nor the default branch lists the selector, or when a lookup wouldn't reach it: the lists name it past the N candidates, or the remote cache no longer has it. The new entry is the lineage's newest, so the next lookup tries it first. A selector too large for the entry is stored under its own key first, with every entry that names it. A task without inference stores the result alone.
- **After a remote hit:** the same rule decides. A hit through a selector that the base's index lists and the default branch's doesn't adds the selector to the run's own lineage, as a run of the task would. So does a hit through a selector the machine held, when a lookup on a machine without it wouldn't reach it.
- **After a remote hit under the base's lineage:** store the result again under the run's own lineage, with the value as fetched and the blob's name without its bytes ([Copying results](#copying-results)). The store runs in the background with the index entries. One that fails is logged, and the run then stores no manifest.
- **At the end of the run:** store one run manifest, if the run stored a result: one that a task built, or one it copied.

A task that ran costs one store, as today, and one more small one when its path set is new to its branch and to the default branch: the index entry. A selector too large for the entry adds a second. A hit from the local store, or under the default branch's lineage or the run's own, stores nothing, as today. A hit in a stack, under the base's lineage, stores the result again without its archive, and the index entry when the default branch's and the run's own lists lack it. A selector that a lookup wouldn't reach adds an index entry to a run and to a hit.

### Restoring outputs

A hit unpacks its result's archive over the worktree. With a result for each input state, unpacking alone leaves the files of another state behind: after a build of state B, a hit for state A puts A's files next to B's. A run of a tool that empties its output folder leaves A's alone.

The local store keeps, for each worktree, the files that each configuration put there, each with its size and modification time. A configuration is a weak fingerprint together with the envs that the run's tools asked for: everything a result depends on except the content of its inputs. Results are shared by configuration, so the records are too. Two tasks that run one command share a record, and a task that builds one of two targets by an env has a record for each. A hit removes a recorded file only when the run of its result removed that file or emptied the folder that holds it, and where a result can't tell what its run does to a recorded file, the task runs. The records describe the worktree and name no result, so they outlive the results: `vp cache clean` and a new cache version leave them (see [Layout](#layout)).

- **After a run,** the configuration's record holds the files the run wrote and the files of the record that the run left unchanged. With output globs, the files it wrote are the matches that are new or changed since the task started. With inferred outputs, they are the tracked writes. A file the task also read is one of them when the record held it, when the run created it, or when it is a state file that a record vouches for (both below). Any other file the task read and wrote may be a source file that a formatter rewrote, and those are never the runner's to remove. The record marks the files that a failed run wrote, until a successful run writes them again. It also notes the files the run both read and wrote, each as the run left it.
- **A result's archive holds the outputs of its run.** With output globs, those are the files the globs match. With inferred outputs, they are the files the run wrote. Of the files that earlier successful runs and hits of the same configuration put there and that this run left unchanged, the archive takes the ones the run read, as a bundler does that compares an asset with the file on disk and skips the write. It takes all of them when the run carried state (below): `tsc --incremental` rewrites the outputs whose sources changed and leaves the rest without looking at them, and a restore of that run's result needs both. A file that the run neither wrote nor read, and that no state stands for, stays in the record and out of the archive. A build whose output folder an input file picks leaves the other target's folder alone, and a hit of its result doesn't bring that target back as it was. A tool that empties its output folder removed the old files itself, so its archive holds none of them.
- **An archive takes no file from another configuration's record.** The other target of the task, or the outputs of the command the task had before, were in the worktree when the run started. The run didn't make them, and a restore that brought them back would replace a newer build of the other target.
- **A result names the files of its archive.** It lists the path of each file and symbolic link. A lookup compares a result with the worktree by that list and reads no archive: it checks a remote result before it downloads the blob, and a hit plans what it removes without a pass over the archive. A download keeps a blob only when the archive holds the listed files, and unpacking writes no other file, so an archive that holds anything else counts as a damaged one.
- **A file that a run read and wrote may carry state.** A compiler's build info tells its next run which outputs to skip. The runner sees neither the skipping nor the outputs the file stands for. A file the run created carried nothing in: `tsc --incremental` in a fresh checkout looks for its build info, finds none, and writes every output. The runner takes a file as created by the run when its creation time is later than a reference taken before the task started, or when a record held the path before the run and the file was gone then or has another id now, as after a delete and a new write. A file that a rename put in place counts only in a folder the run created. Every other file the run read and wrote is a state file, and so is a known state file that the run read and left alone. A file the run created is a plain output, and the record takes it like any other write: a bundler that compares an output with the file on disk reads each output before it writes it, and the archive of a later run that skips one has to hold it.
- **A result is whole when the records cover what its state files stand for.** For each state file, a configuration of the task must have left it as the run found it, with a record that is complete and whose files are all unchanged. That record vouches for the file: it is the task's own, and the record of the run's configuration takes it. The archive rule above then carries in the outputs the tool skipped. For a state file that another configuration left, the run must also have rewritten or removed every file of that configuration's record, because the archive takes none of them. Output globs next to `auto` add files to the archive and tell nothing about the outputs the tool skipped, so they don't make a result whole. A task that lists its outputs without `auto` has no state files: its globs are the complete list. A whole result's archive also takes a state file that the run read and left alone, so a restore brings the build info that describes the outputs.
- **Any other result of a run with state files is bound to its tree.** The records don't cover what the tool skipped: the tool built the tree outside `vp run`, another task rewrote an output, someone edited one, the outputs came with a copied tree, or `vp cache clean --all` removed the records and left the compiler's files. A lookup takes such a result only where each of its state files is there with the recorded content. There the tool would find everything up to date, and a run would write nothing new. The hit unpacks what the run wrote and removes nothing. The result stays in the local store and is never uploaded. A record becomes complete again with a hit of a whole result, or with a run that creates its state files. The run's summary says that the result is cached for this worktree only, and `vp run --last-details` names the state files and the two ways out: delete them once if the task can rebuild them, or list the task's outputs in `output` without `auto`.
- **A whole result is used only where it fits the state in the worktree.** A state file of the result that the archive doesn't hold must be missing or have the recorded content. When the worktree's record of the configuration knows a state file that is on disk, one that the last run carried in or one that it made, the result has to restore it, list it, or name it as an input. A build that found everything up to date wrote nothing, so its result holds no file and knows no state: the outputs it stands for came from another task, from a build outside `vp run`, or from before `vp cache clean --all`. After a full build on another input state, the record knows the new build info. A hit of the empty result would leave that build's outputs in place as if they were its own. So the task runs.
- **A result names the files of a failed run that its run left in place.** The record can't tell a log that a failed run left from an output that a compiler wrote before it reported an error and that its next run skips. An archive that held such a file would bring a failed run's log into other worktrees, and an archive without it would restore half a build. So the archive leaves the file out, and the result lists it with its content hash, as one of its [checks](#fingerprints). A lookup takes the result only where every listed file is there with that content, and the hit leaves those files. Elsewhere the task runs.
- **After a hit,** the record holds every file of the archive. A file that the result lists as left in place gets no entry from the hit: the lookup checked its content, and this worktree may never have built it. An entry the record already had for it stays as it was. A file that was there before the restore and that no record of the task held enters the record as one to keep: no hit removes it, and a run that leaves it unchanged carries it into its archive by the rule above, as an incremental compiler's run does. The archive of a task with output globs holds every file they matched, a hand-made one too, and outputs that a copied tree brought along belong to an incremental build as much as the ones a restore creates.
- **Before a hit unpacks,** it removes the recorded files that the run of its result is known to remove (the next two points), a failed run's too, then the folders this leaves empty. It keeps a file that changed since the record took it, a file that was there before a hit restored it, a file the result names as an input or lists as left in place, and a file the task's `output` config no longer covers. If a file can't be removed, the restore fails, as when the archive can't be unpacked.
- **A result tells what its run did to the files the task had put into the worktree.** A task's configurations are the ones that ran under its name in the worktree. Before a run starts, the runner notes which of their recorded files are as recorded, the run's own configuration included, and lists the files directly in each folder that holds one. After the run, a recorded file was left as it was, removed, or rewritten. A rewritten file tells nothing: two targets may write one common file. The result keeps the rest in two forms. It names a folder that the run emptied: the run removed at least one recorded file directly in it, no file that was directly in the folder is still as it was, and the run listed the folder, or the folder is gone or was made anew. Each mode of a build tool empties the output folder they all write to this way. In every other folder, the result names each file the run removed and each file it left, unless its archive holds the file. A file that the run left stands for itself alone. File tracking doesn't see a removal, so a tool that removes a stale file by its name leaves no trace when the file isn't there, and the files that a run left in a folder say nothing about a file that comes later. The folders below an emptied folder need a note of their own. The result carries these notes, so they hold for one input state: a config file that turns the tool's cleaning off gives results that name the files the run left.
- **A hit does to those files what the run of its result did.** It removes a recorded file from a folder the run emptied, and a file the result names as removed. It leaves a file the result names as left. For any other recorded file that the archive doesn't hold, nothing tells whether a run would remove it, in the folder the archive writes to or in any other: a build that removes its output folder and writes nothing on this input state has an empty archive. The lookup then passes the result over and the task runs. That run meets the file, and its result takes the place of the one without a note. A result from an empty tree, as CI makes them, carries no notes: the first time one meets a file of the task that it doesn't hold, the task runs once.
- **A dry run plans the same restore and changes no file.** In the JSON of `vp run --dry-run`, a hit that would remove a file counts as a write, like one that restores a file, so the steps that wait on it are `unknown`. A result in the remote cache gets the checks of a real run, by the files it names, and the dry run downloads no archive.

A file that the runner never saw the task write stays where it is: [Costs and risks](#costs-and-risks) lists the cases.

`output: []` turns restoring off, as today. Its result holds no files: a hit skips the task and writes nothing, and its configuration's record holds no files, so the hit removes none either. Files that such a task writes anyway stay as its last run in the worktree left them.

### Walkthrough

`@acme/ui` has `build: tsdown`. The build reads `src/index.ts` and `src/button.tsx`. Its selectors are small, so each is stored inside its index entry.

| Run                                                           | Index read                  | Result                                                       | Stored                                                   |
| ------------------------------------------------------------- | --------------------------- | ------------------------------------------------------------ | -------------------------------------------------------- |
| Push to `main`                                                | `main`: empty               | Miss, runs                                                   | Selector S1, index `main` → S1, result under `main`      |
| PR `feat` edits `button.tsx`                                  | `feat`: empty, `main` → S1  | S1's fingerprint has no result. Miss, runs                   | Result under `feat`                                      |
| `feat`, second push, edits `README.md`                        | `main` → S1                 | Same fingerprint. Hit under `feat`                           | Nothing                                                  |
| PR `other` on `main` makes the same edit to `button.tsx`      | `other`: empty, `main` → S1 | Its fetch names `other` and `main` keys. Miss, runs          | Result under `other`                                     |
| PR `feat-2` on `feat` adds `card.tsx` and imports it          | `main` → S1                 | `index.ts` changed. Miss, runs, and the run reads `card.tsx` | Selector S2, index `feat-2` → S2, result under `feat-2`  |
| `feat-2`, a task whose path set `feat` changed                | `feat` → its selector       | Hit under `feat`                                             | The result again under `feat-2`, index entry in `feat-2` |
| `feat` merges, push to `main`                                 | `main` → S1                 | No result under `main` for the merged files. Miss, runs      | Result under `main`                                      |
| PR `fix` on `main`, opened after the merge, edits `README.md` | `fix`: empty, `main` → S1   | Same fingerprint as the push. Hit under `main`               | Nothing                                                  |
| New worktree on `feat`, after a build in another one          | Local index → S1            | Hit from the local store, no request                         | Nothing                                                  |

A merge queue changes nothing here: its run reads `main` and stores nothing, and the push in the "`feat` merges" row builds as it would without one.

## Local cache

- **One store per repository, in the user's cache directory.** `vp` keeps one directory per project under its cache directory, `~/.cache/vite-plus` by default. It names the directory from the path of the repository's common git directory, which every worktree resolves to the same path. A workspace outside a git repository gets a directory named from its root. The task cache takes one subdirectory of the project's directory, and other tools can take their own, as Rolldown's cache may.
- **Nothing stays in the checkout.** `node_modules/.vite/task-cache` goes away. The store keeps each worktree's last run of each task, so a miss compares against the run the developer made in this checkout.
- **The same records, without a lineage.** Index entries, selectors and results. Every worktree and every branch on the machine reads every record, the results that remote hits brought in included. Lineage keeps the default branch's CI builds apart from pull requests' toolchains, and the builds of one machine share a toolchain. The local index keeps entries until they pass the age limit, and a lookup tries N of them. A local result also lists the files that matched the input globs.
- **Archives are immutable.** A second input state adds an archive and leaves the first. [Limits](#limits) says when the store removes them.
- **`VITE_CACHE_PATH` names the store's folder.** Worktrees that name the same folder share results.
- **A run that can't write the store runs without a local cache.** It prints one notice, executes its tasks, and still uses the remote cache. It saves no summary for `vp run --last-details`. `vp`'s other caches skip a failed write the same way.
- **CI runners work the same way.** A runner that keeps the local store between jobs shares it across the jobs' branches. A hosted runner starts each job with an empty store, and a store that `actions/cache` or GitLab's cache carries between jobs comes back only on branches that the platform lets read it. A self-hosted runner that keeps the store on its disk gives a push to `main` what a pull request's job built there, as it gives that push the rest of what earlier jobs left on the machine ([Costs and risks](#costs-and-risks)).

Records hold paths relative to the workspace root, as today, so one worktree's records fit another's. Outputs that embed absolute paths carry them into the other worktree. Remote hits from CI have the same limit.

### Layout

```text
<cache>/projects/<name>-<id>/        one project: a repository and its worktrees
├── CACHEDIR.TAG                     marks the directory as a cache for backup tools
├── project.json                     the repository's path; its mtime is the last use
├── task-cache/
│   ├── v<N>/                        the results
│   │   ├── cache.db                 SQLite: records, and each worktree's last run and summary
│   │   └── archives/<aa>/<result key>.tar.zst
│   └── worktrees/v<M>/
│       └── worktrees.db             SQLite: the files that tasks put into each worktree
└── rolldown/                        reserved for Rolldown's cache
```

- **`<cache>` is `vp`'s cache directory:** `~/.cache/vite-plus` on macOS and Linux, `%LOCALAPPDATA%\vite-plus\cache` on Windows. `XDG_CACHE_HOME` and `VP_HOME` move it, as they move the rest of `vp`'s files.
- **`<name>-<id>`** joins the repository's folder name and a digest of the path of its common git directory. The client finds that directory by reading `.git` and `commondir`, without running git. The workspaces of one repository share the project's directory, and a submodule is a project of its own. Moving the repository gives it a new directory.
- **The task runner takes `<cache>` from the program that embeds it.** `vp` passes its cache directory. An embedder that passes none keeps today's folder in the workspace.
- **`<N>` is the cache version.** Worktrees whose `vp` versions differ in it use separate folders and share no result until both upgrade.
- **`<M>` is the version of the worktree records.** It changes when their layout or their meaning does, which a new cache version rarely brings. The first runs after an upgrade then still know which outputs each task left in the tree.
- **Backups.** The project's directory carries a `CACHEDIR.TAG`, and on macOS the attribute that keeps Time Machine from copying it.
- **Tracking ignores the store.** It sits outside the workspace, where file accesses aren't tracked. A store that `VITE_CACHE_PATH` puts inside the workspace keeps today's exclusion.
- **The store trusts every account that can write its folder.** A run uses any folder it can write and checks neither owner nor mode, as today. By default the folder sits in the user's home directory. Pointing `VITE_CACHE_PATH` or `XDG_CACHE_HOME` at a folder other accounts can write shares results with them.
- **`vp cache clean`** removes the results of every cache version, and the folder that earlier versions left in `node_modules/.vite/task-cache`. It keeps `worktrees`: the next run executes its tasks and still knows the files they left. `vp cache clean --all` removes the project's `task-cache` whole. Both leave the other subdirectories and other projects.
- **`vp cache dir`** prints the project's `task-cache` folder. CI setups that persist the local cache between jobs take the path from it.

### Database

The store keeps its records in SQLite, as today. Archives stay files. `cache.db` holds the results:

| Table            | Key                                               | Value                                                             |
| ---------------- | ------------------------------------------------- | ----------------------------------------------------------------- |
| `index_entries`  | Weak fingerprint, selector digest                 | Created and last-used times                                       |
| `selectors`      | Selector digest                                   | The compressed selector                                           |
| `results`        | Strong fingerprint, a digest of the result's envs | The result, created and last-used times                           |
| `last_runs`      | Worktree, task identity                           | The run's weak-fingerprint fields, selector digest and result key |
| `last_summaries` | Worktree                                          | The last run's summary, for `vp run --last-details`               |

`worktrees.db` holds the worktree records:

| Table            | Key                                    | Value                                                                                                                                                                                       |
| ---------------- | -------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `config_outputs` | Worktree, configuration                | The files its runs and hits put into the worktree, each with its size, modification time, file id and how it got there. The files its last run read and wrote. Whether the list is complete |
| `task_configs`   | Worktree, task identity, configuration | When the task first ran or hit under the configuration                                                                                                                                      |
| `worktrees`      | Worktree                               | When a run last used it                                                                                                                                                                     |

- **A strong fingerprint can hold several results,** one for each state of the envs the task's tools asked for. A lookup reads them newest first and takes the first whose envs match.
- **`last_runs` points at records.** Worktrees on the same commit name the same selector and result, so the store holds their observations once. A miss explanation reads them through the row.
- **A worktree is named by its workspace root's path.** A repository that holds several workspaces keeps a last run for each.
- **A configuration is named without the cache version.** Its name is a digest of the weak fingerprint's fields, the envs the run's tools asked for with their values, the OS, the architecture and the version of the worktree records. A `vp` that encodes those fields another way gives each configuration a new name. The old record then reads as another configuration of the task, and its files as another mode's.
- **A scan drops the record entries whose files changed.** Before a run, and in a lookup of a task with several configurations, the runner compares each recorded file of the task's configurations with the disk, once per path. An entry whose file changed or is gone can no longer be removed or archived, so the scan deletes it, and a record it leaves empty. The store then holds one entry for each output on disk, however many configurations wrote to the path before.
- **WAL mode, as today.** A reader in one worktree doesn't wait for a writer in another. SQLite admits one writer at a time: a write transaction holds one task's records and never spans a task.
- **A writer waits up to 5 seconds for the lock,** as today. A write that times out is dropped, and a later run misses.
- **An archive lands before its result's row.** The run writes the archive under a temporary name, renames it, then inserts the row. Removal goes the other way: the row first, then the archive. A lookup opens the archive of the result it takes and runs the task when the archive is gone. The restore reads the open archive, so a removal in between doesn't fail it.
- **Last use.** A hit updates a record's last-use time when the stored time is over an hour old. The run writes those updates in one transaction at its end.
- **A database SQLite reports as damaged** is deleted, `cache.db` with its archives. The run goes on with that database empty and keeps the other.

### Limits

| Limit         | Default                    | Applies to                                                             |
| ------------- | -------------------------- | ---------------------------------------------------------------------- |
| Record age    | 7 days since last use      | Index entries, results and their archives                              |
| Idle worktree | 30 days since its last run | Its rows in `last_runs` and `last_summaries`, and its worktree records |
| Idle project  | 30 days since any run      | The project's whole directory                                          |

- **The age limit skips records that a `last_runs` row names.** A worktree hits its own last state however long ago it ran, as today, until the worktree itself counts as idle.
- **A selector goes when nothing names it.** It has no last-use time. Trimming removes a selector that no index entry and no `last_runs` row names, so an index entry never points at a selector the store dropped.
- **Trimming drops the rows of a worktree whose folder is gone,** without waiting for the idle limit.
- **A run trims at its end,** at most once a day per project and database. It claims the turn in the database, so two runs don't trim together.
- **That run also removes other projects' directories that pass the idle limit.** A deleted or moved repository leaves a directory that its own runs will never trim.
- **Trimming removes archives older than an hour that no row names.** A crash between the rename and the insert leaves them.
- **The record age matches the reference server's:** 7 days since the last use.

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

Under this RFC a remote miss is a `404` on a strong fingerprint, or entries whose envs differ from the current ones. Those entries name the env that changed. After a `404` no entry under the same key remains to compare with, so cold machines also lose file-level reasons such as `'src/button.tsx' modified`. The run manifest covers both losses, with one exception: for a file that an input glob matched, it says that those files changed and can't name one.

### The run manifest

A run that writes to the remote cache stores one manifest at its end, keyed by lineage, if it stored a result: one that a task built, or one it [copied](#copying-results). The manifest lists the tasks that ran and the ones that hit. A run that stored no result built no state and stores none. The server keeps the newest N per lineage.

A lookup on a machine with no run of the task to compare with fetches the manifests of its lineages, once per run, with its first requests. When the lookup misses both stores, the client takes the newest manifest that lists the task. It compares weak-fingerprint fields first. When they match, it compares the pre-run fingerprints: a difference says that the files matching the input globs changed. When those match too, it fetches that run's result and compares observations.

- **Cost:** one store per run that stored a result, one fetch per lineage per run on a machine without a run of its own, whether its lookups hit or miss, and one fetch per miss whose pre-run fingerprint matches. The manifest fetches go out together, alongside the lookup's first requests, so they add no round trip to a lookup that makes more than one. The [first fetch to an endpoint](#client-http-changes), which goes alone, is one of the lookup's own. The result fetch adds one to the ones the lookup has made: index and result, and a selector between them when no index entry carries it.
- **Better baseline than fallback:** the last run of this branch that stored a result, then its base's, then the default branch's.
- **Off the task's path.** A task doesn't wait for its reason. A reason that is ready when the lookup ends, with the manifests in memory and no result to fetch, shows on the inline line, as on a cold machine today. Otherwise the task starts, its inline line shows the miss without a reason, and the client reads the reason in the background. That reason appears in the full summary alone (`--verbose` and `vp run --last-details`).
- **At the end of the run, up to 300 ms.** Once its tasks are done, the run waits for the reasons still on their way, once for all of them and alongside its uploads. It drops the ones that haven't arrived by then, with their requests.
- **A dry run waits at the lookup, up to 300 ms.** `vp run --dry-run` starts no task, and its lines are all it shows of a miss.

### Removing fallback without a breaking change

1. Against a version 1 server, the client treats a `fallback` response as a miss and sends an empty `secondary_key`. The server then keeps one association row per namespace.
2. A version 2 server accepts requests without `secondary_key` and stops writing associations. The client sends it none.
3. The server drops the table. The client drops version 1's request shape when no version 1 server remains.

An older client against a newer server gets `exact` or `404`, both of which it handles. The cache version changes with this RFC, so old and new clients share no entries at any step.

## Client HTTP changes

A lookup makes more requests than today's fetch and download. A hit of a task with inferred inputs takes 3 on a cold CI machine when an index entry carries the selector and 4 when the selector has its own record: the index, the selector, the probe and the download. A developer machine that holds the selector takes 3, of which the index fetch runs beside the probe. A task that names its inputs takes one fetch, hit or miss, and a download on a hit, as today. A cold miss of a task with inferred inputs makes at most 4 fetches, against one today. A lookup sends its requests in parallel, and so do the other tasks that start with it. The server's endpoints don't change. The client changes how it connects for one of them and caps how many it sends at once:

| Requests                  | Today           | With this RFC                                                     |
| ------------------------- | --------------- | ----------------------------------------------------------------- |
| `fetch`                   | Pooled HTTP/1.1 | One HTTP/2 connection per endpoint, at most 16 requests in flight |
| `store` and blob download | Pooled HTTP/1.1 | Pooled HTTP/1.1                                                   |

- **Fetches share one HTTP/2 connection.** Index, selector and result fetches are small, a few keys each. On HTTP/1.1 each fetch in flight needs its own connection, and a CI job starts with none, so a burst of lookups pays one TLS handshake per connection. Multiplexed, the burst pays one.
- **The first fetch to an endpoint goes alone.** The others wait for its answer. It opens the connection they share, where a burst that found none open would open one per fetch, and its answer states the server's version.
- **At most 16 fetches are in flight per endpoint.** Today the client caps uploads alone, and an HTTP/2 connection carries any number of requests at once. The reference server admits 32 reads per isolate and holds the rest for up to 10 seconds, which is also the client's fetch timeout. Four tasks that look up together, the default concurrency, can send that many.
- **Stores and blob downloads stay on pooled HTTP/1.1 connections.** The client moved every request to HTTP/1.1 in [vite-task#1016](https://github.com/voidzero-dev/vite-task/pull/1016), after a shared HTTP/2 connection stalled for 31 seconds alongside a failing upload and 28 fetches failed at once. Large bodies stay off the connection the fetches use.
- **The rest of that change stays:** the 10-second fetch timeout, the retries, the cap of 4 concurrent uploads, and the outage breakers. The HTTP/2 connection sends keep-alive pings, so a stalled connection closes and the retry opens another. A fetch that still fails is a miss.
- **Servers need no change.** The client negotiates HTTP/2 per connection and falls back to HTTP/1.1 where the server doesn't offer it.
- **Cost:** the client takes back the HTTP/2 dependency that [vite-task#1016](https://github.com/voidzero-dev/vite-task/pull/1016) dropped. Nobody has measured the gain.

## Server changes

| Change                                                                       | Needed for                                              |
| ---------------------------------------------------------------------------- | ------------------------------------------------------- |
| Answer a fetch that names several keys with the entries of each              | Reading every lineage of a lookup in one request        |
| Keep blobs under the names that stores give them, apart from entries         | Archives stored once, copies without an upload          |
| Accept pull requests from the same repository whatever their base            | Stacked pull requests writing                           |
| Accept pushes to any branch, in place of one registered branch               | Pushes to release and feature branches storing          |
| Drop the least recently used records when full, and expire records by disuse | Stores that never fail for volume, hits that don't age  |
| Operators turn on pull request uploads and raise the entry limit             | Pull requests writing. A key now holds one input state. |
| Make `secondary_key` optional, then remove associations                      | Removing fallback                                       |
| Ignore the request fields it doesn't know                                    | Later versions adding fields without a refused request  |
| Send `VP-Remote-Cache-Protocol: 2` on every response                         | The client's notice about an old server                 |

Fetches of several keys, named blobs, the acceptance rules and the drop policy are code changes: to what a fetch reads, to what a store carries, to the write policy, and to how records leave. The header ships with them, with requests that lack `secondary_key` accepted, and with unknown request fields ignored: a server that states version 2 does all of them.

**Write policy.** The server decides by the event that its token signs, with no list of branches. It takes stores from pushes to any branch of the repository, and from pull requests of the repository whatever their base where the namespace turns pull request uploads on. It answers `403` to every other writer: pull requests from forks, which have no token, `pull_request_target` runs, whose job can build a fork's code with the base branch's token, merge queue runs, scheduled and manual runs, and runs on tags. A push to a branch is as trusted as a pull request from it, and both write that branch's lineage. Entries that nobody reads go first when a namespace is full, so pushes to short-lived branches don't push out the default branch's records. A server that authenticates stores another way applies its own policy to that credential.

**Several keys per fetch.** The server reads each key as it reads the one key of today's fetch, and answers with the entries of every key that holds any. It fails the whole request when it can't read one of them. It reads the keys in order and stops when its answer reaches its budget. The reference server counts the bytes of the values in its answer, which it knows from each entry's row before it reads the value, and stops before a key whose entries would take the answer past the budget, unless that key is the first. An answer then never outgrows the budget by more than the first key's entries, and the server knows its length before it sends it.

**Named blobs.** A blob lives apart from the entries that name it. A store with bytes writes them under the blob's name and replaces what the name held, which an object store does atomically, so a reader gets the old bytes or the new ones. Within the server, a name can point at an object of its own, as today's generations do: a new upload writes a new object and moves the name, and the old object goes once nothing points at it. A store that names a blob without bytes checks that the name exists and adds its entry in one transaction, so a blob that is being deleted gains no entry.

**Drop policy.** The reference server drops records by use, as the local store does:

| Rule             | Reference server                                                                                              |
| ---------------- | ------------------------------------------------------------------------------------------------------------- |
| A use            | A fetch that returns the entry                                                                                |
| Recording a use  | At most once a day per entry, after the response is sent                                                      |
| Expiry           | 7 days after the entry's last use                                                                             |
| A full namespace | The least recently used entries go to make room. No store is refused for volume                               |
| Entries per key  | N, 8 by default. A store past N drops the key's least recently used entry. A fetch lists entries newest first |
| A blob           | Goes with the last entry that names it                                                                        |

- **A record in use stays.** Every push to `main` reads the results of the tasks it didn't change, so they stay while pull requests' entries that nobody reads go. A task whose inputs never change hits for as long as runs read it.
- **A use costs a write once a day.** Reads outnumber stores, and recording each one would put a write on every fetch: the default branch's index lists and its results for unchanged tasks are read by nearly every run. Recording a use only when the stored time is a day old bounds the writes by the number of entries used each day, and the write after the response keeps it off the fetch's path. Expiry and eviction need no finer time: a day moves a 7-day expiry by at most a day, and entries used on the same day are equally recent for eviction. A server with cheap writes can record every use.
- **A blob goes with its last entry.** A store records which blob its entry names. Dropping an entry checks whether another entry names the same blob, and deletes the blob when none does, in one transaction. No entry outlives its blob, and a blob's bytes leave as soon as nothing names them. Dropping an entry whose blob another entry names frees no blob, so a full namespace drops entries until it fits.
- **A fetched entry that the client then turns down still counts as used,** such as a result whose envs differ from the run's. It stays a little longer than it needs to, and so does its blob.
- **Reads need no token,** so any reader keeps the records it reads alive, a fork's pull request among them. That costs storage, which the namespace's limits bound.

**Cleanup.** Three events drop an entry on the reference server:

- A store that gives its key more than N entries drops the key's least recently used one.
- A store that takes the namespace past its key or byte limit drops the namespace's least recently used entries until it fits.
- A daily sweep drops the entries unused for 7 days.

Dropping an entry is one transaction: it deletes the entry's row and its value object, and when no other entry names the entry's blob, it marks the blob deleting and deletes its object. Two more cleanups run beside it:

- **Replaced bytes.** A store with bytes for a blob name that exists writes a new object and moves the name to it. The old object goes once the move is committed.
- **Abandoned uploads.** A store that fails after uploading bytes and before adding its entry leaves bytes that nothing names. The server removes them as it removes an abandoned generation today, and a lifecycle rule on the bucket is the last backstop.

A store that names a blob without bytes either adds its entry before a drop marks the blob, and keeps it, or finds it marked and gets `404`. A fetch that returns an entry whose blob a drop deletes right after misses at the download.

## Compatibility

Every key carries the cache version, so old and new clients share no entries and nothing migrates. The endpoints keep their shape, so each pairing of client and server works:

|            | Old server                                                                                                                                            | New server                                                          |
| ---------- | ----------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------- |
| Old client | Today                                                                                                                                                 | Hits as today. A cold miss loses the reason that fallback supplied. |
| New client | Works, with a notice. One fetch per key. Runs store where the server's write policy admits them, under their own lineage, and no run copies a result. | This RFC                                                            |

- **The table's store rules are those of the GitHub Actions token.** A custom `Authorization` header in `cache.remote.headers` turns that token off. A run with one sends every store to either server, and the server's policy for that credential decides, as today.
- **A version 2 server answers a fetch in the shape a version 1 client reads.** A fetch with `key` gets `kind: "exact"` and `entries`, which that client requires.
- **The lineage needs no server support.** It sits in the key, which every server keeps opaque. A version 1 server that takes pull request uploads keeps a new client's pull request results apart from the default branch's, which fixes [vite-plus-remote-cache-cloudflare#42](https://github.com/voidzero-dev/vite-plus-remote-cache-cloudflare/issues/42) for new clients. An old client's keys carry no lineage, and the cache version keeps them apart from new ones.
- **A version 1 server names blobs itself.** The client uploads each archive with its entry, and downloads it by the `blob_id` that the fetch returns. It still checks the bytes against the hash its result records. A copy names a blob in place of uploading it, which a version 1 server can't take, so the client copies nothing there: a pull request stacked on another then runs the tasks its base built.
- **The server keeps its 16 KiB key limit while old clients remain.** New keys are a digest and a branch. Old clients send whole keys.
- **The client picks a request's shape by the server's version.** A version 2 server gets requests without `secondary_key`. A version 1 server gets the field empty, which today's reference server accepts, one key per fetch, and every blob with its entry.
- **A new client says when its server is old.** A version 1 server sends no `VP-Remote-Cache-Protocol`. It refuses the run's first request, and its answer to the repeated one gives it away, the `404` of a server that holds nothing included. A run that got such an answer prints a notice below its summary, once: the server's version, the version the client expects, and what the gap costs. An error status without the header can come from a proxy in front of the server, so it doesn't count. A run that sends no request, such as one with only local hits, prints nothing.

## Changes to existing behaviour

- The cache version goes up. Local and remote caches start empty.
- Results move from each workspace's `node_modules/.vite/task-cache` to one store per repository in the user's cache directory. `vp cache clean` clears it for every worktree, and removing `node_modules` no longer does. `vp cache clean` keeps the record of the files that tasks put into each worktree, and `vp cache clean --all` removes that too.
- A run that can't write the user's cache directory runs without a local cache and prints a notice. Today the cache sits in the workspace, which such a run can write.
- Running `vp run` in a second worktree hits results the first worktree produced.
- A local miss no longer deletes the previous state's result.
- A hit removes a file that the task wrote into the worktree on another input state or in another mode only when the run that made its result removed that file or emptied its folder. A result that meets a file of the task it knows nothing about isn't used, and the task runs once. Today a hit unpacks over what is there.
- The result of a task with inferred outputs also holds the outputs that an earlier successful run or hit of the same configuration put into the worktree and that its own run left unchanged, when the run read them or carried state that stands for them. Today it holds the files its run wrote.
- A result made next to files that an earlier failed run left is used only where those files are there unchanged, and the task runs elsewhere. Today such a result is used anywhere.
- The result of an incremental run whose earlier outputs the store doesn't know, as in a tree built outside `vp run`, is used only next to the build info its run left, and isn't uploaded. The run's summary says so. Today such a result is used anywhere and restores the files of one run.
- A task with `output: []` that still writes files can hit a state other than its last run in the checkout. The files it wrote then come from that last run. Today a local hit is the last run's state, and a remote hit leaves the files as they are, as it does here.
- On a cold machine, a miss's reason comes from the run manifest. The task doesn't wait for it: a reason that arrives after the task started appears in the full summary alone, and the run waits up to 300 ms for such reasons once its tasks are done.
- On a cold machine, a miss caused by a file that an input glob matched says that those files changed, without naming one. A machine that ran the task before names the file, as today.
- A default-branch run after a merge still runs the tasks the pull request changed.
- A pull request's run stores to the remote cache where the server's write policy admits pull requests, under its own branch's lineage. Today's reference server admits pull requests that target the registered branch in a namespace that turns pull request uploads on, and a version 2 server admits stacked ones too.
- A push to any branch stores to the remote cache, under that branch's lineage. Today's reference server takes stores from pushes to its one registered branch alone.
- A pull request restores what the default branch, its own branch and its base branch stored. In a namespace that takes pull request uploads today, it no longer restores what an unrelated pull request stored, and a default-branch build no longer restores what a pull request stored.
- `vp run --dry-run -vv` lists the outputs of a result in the remote cache, and `baseline.outputs` in its JSON is always a list of paths. Today the outputs read `(not downloaded)`, and `"notDownloaded"` in the JSON.
- A fetch names several keys. The client sends `fetch` requests over one HTTP/2 connection, at most 16 at a time. Stores and blob downloads stay on HTTP/1.1.
- The reference server keeps a record for 7 days after its last use, where today an entry expires 7 days after its store whatever its hits. A full namespace drops its least recently used records, where today it refuses stores.
- A blob is checked against the hash its result records before it is unpacked. A blob that differs is a miss.

## Costs and risks

- **A miss hashes every path of its candidate selectors.** Today validation stops at the first changed file, and a strong fingerprint needs every path. The reason for the miss reads the lookup's table, and the fingerprint after the run hashes the task's inputs again, as today. So a miss reads each input twice. Today's reads each once, and a second time the ones it checked before it found a changed one. In the implementation, one file that two tasks read is hashed 2, 2, 4 and 2 times over the input states A, A, B and B, as today. A task with several candidate selectors also hashes the paths that only the other selectors name.
- **A lookup makes more requests.** A cold hit of a task with inferred inputs takes 3 or 4 requests, against two today, and a cold miss takes up to 4 fetches, against one. A fetch names up to 3 keys per candidate, and the reference server reads the entries of each key it names, so its reads grow with the lineages a run reads. [Measured request cost](#measured-request-cost) has numbers from an earlier client that sent one key per fetch. [Client HTTP changes](#client-http-changes) caps the fetches in flight.
- **The key count grows.** Today a namespace holds about one key per task. Here each input state of each task is a key, and so is each selector with a record of its own, each index list and each lineage's manifest. A copied result adds a key, and so does every lineage that stores a result of the same state, while its archive is stored once. The reference server counts keys against a limit, 20,000 by default, and drops its least recently used records to stay under it. A namespace too small for its traffic drops records that a later run would have hit: the results of tasks that only the default branch's runs read go first when pull requests store faster than those runs read. Operators raise the limits.
- **A writer can put files into any branch's builds, the default branch's included.** A pull request's job holds a token that stores under any key, and nothing checks that a key's lineage is the writer's. A job that stores under `/main` reaches every default-branch build and every pull request, and a restore writes the archive's files into the worktree. The same goes for an outdated or modified client that writes the wrong lineage. The design trusts every writer ([Security model](#security-model)): a repository that can't keeps pull request uploads off.
- **A developer machine's base depends on `gh stack`'s file format.** The client reads `schemaVersion` 1 and takes no base from another version, so a new format costs developer machines their base until the client reads it. A stack that another tool keeps gives no base either, and a branch without a base reads its own keys and the default branch's.
- **A task that only pull requests run is built once per pull request.** No push builds it, so the default branch's lineage never holds its result, and a pull request reads none from an unrelated one. The first run of each pull request executes the task, and that pull request's later runs hit. No option shares those results across pull requests: [Alternatives considered](#alternatives-considered) says what that would take.
- **Right after a merge, a new pull request waits for the push's results.** The merged pull request's results sit under a lineage that a new pull request doesn't read. A pull request opened on the merged commit hits once the push to the default branch stored its results, and runs the tasks until then.
- **A copied hit costs a small store.** Each task that hits under its base's lineage stores its result again, once per pull request and input state: the next run finds the result under its own lineage. It uploads no archive, and adds the run's manifest.
- **A hit from the local store copies nothing.** A runner that keeps the local store between jobs, a self-hosted one for example, can hold its base's result there. The run then reads no remote record and stores none: the pull request's lineage doesn't get the result, and a pull request stacked on it runs the task once.
- **Small stores are costly on the reference server.** A store reserves about 10 MiB whatever its size ([vite-plus-remote-cache-cloudflare#48](https://github.com/voidzero-dev/vite-plus-remote-cache-cloudflare/issues/48)), an isolate admits two at a time, and a run waits for its uploads before it exits. Small stores stay rare: an index entry when a task's path set is new to its branch and to the default branch, when a hit in a stack copies it from the base, or when a lookup wouldn't reach the selector, a second store when the entry can't carry the selector, a result stored again after a hit in a stack, and one manifest per run.
- **A task that alternates between many path sets stores more.** With full lists, the run's own lineage gets 4 of a lookup's 8 turns, or 3 when the run has a base. A task that cycles through more path sets than that stores an index entry each time it returns to one past its turns.
- **Parallel jobs store duplicates.** Jobs of one push that run the same task read the same lists before any of them stores, and each adds its entry. With k such jobs, a selector takes k of a key's N slots, and the list reaches back N/k path sets. The jobs also store k results under one key, and a fetch returns every one.
- **Env states share a key's N entries.** Results of one file state that differ in an env a tool asked for sit under one key. Past N such states under one key the oldest goes, and duplicates from parallel jobs take entries too. A build matrix over such an env with more than N values loses results. Naming the env in the task's `env` config moves it into the weak fingerprint, where each value has its own key. Today every input state of a task shares one key's 8 entries.
- **A cold machine can't name a changed file that an input glob matched.** A remote result leaves out the list of those files, so a miss there says that they changed. Today it names the first one. A machine that ran the task before keeps the list and names the file.
- **Records drop out on their own.** The server drops an entry when it goes unused for 7 days or when the namespace needs room, and a blob with the last entry that names it. An index entry that runs keep reading stays. A selector with a record of its own is read only by machines that don't hold it, so it can go while index entries still name it: a selector that the remote cache lost counts as out of reach, and the next run that ends with it stores it again. A server that can't track use expires entries and blobs by age, and a task whose inputs never change then runs once per retention period.
- **A stacked pull request hits less after the default branch moves.** A `pull_request` run builds the merge of its head and its base. The run of pull request A includes the default branch's newest commits, and B, stacked on A, builds on A's head without them. For a task whose inputs both A and those commits changed, A's result doesn't match what B sees, and B runs the task until A merges those commits in.
- **A cold miss can start without its reason.** The inline line then shows the miss alone, and the reason appears in the full summary. The run waits up to 300 ms for such reasons once its tasks are done, and a reason that takes longer is lost. A reason that compares a fetched result reads the task's inputs while the task runs, so a file the task rewrites can change it.
- **A cold run fetches manifests it may not need.** The fetches start with the first lookup that has no run to compare with, so a run whose tasks all hit makes one fetch per lineage that it doesn't use.
- **A run that stored no result leaves no manifest.** A branch can reach its newest state by hits alone: a revert to a state that an earlier run built, or a first run that restores everything from the default branch. A later miss on a cold machine is then explained against an older run of the branch, or a run of its base or of the default branch, and its reason can name changes that came before the branch's last run.
- **Manifests share N slots per lineage.** A fetch returns up to N manifests, and the client uses one. A workflow with more than N jobs on one OS can push out the last push's manifests before the next push reads them. A cancelled run stores none, and neither does a run whose manifest exceeds the server's value limit, 4 MiB on the reference server. Each case loses the reason for a miss. None loses a hit.
- **The fingerprint misses the toolchain.** A program outside the workspace enters the weak fingerprint by name, and reads outside the workspace aren't tracked. A pull request that changes the Node.js version in its workflow produces results under the same strong fingerprints. They end in its own lineage, so default-branch runs don't read them. The pull requests stacked on it do.
- **Pull requests with the same head branch name share a lineage.** `/<branch>` names a branch, and the remote cache doesn't tell two pull requests with one head name apart. Only pull requests of the repository itself store, so this takes a later pull request that uses a branch name again: it reads the earlier one's results until they drop out.
- **A runner that keeps the local store shares it across branches.** A self-hosted runner that builds pull requests and pushes to `main` from one store gives `main`'s builds what a pull request's job built there, toolchain included, as it gives them the tools and files that earlier jobs left on the machine. A runner that builds pull requests from forks also lets their jobs write the store's files directly. Such runners need a store per job, or separate runners for the default branch.
- **A hit removes only what the runner saw the task write.** Files stay that a tool left when it ran outside `vp run`, and files that were there before `vp cache clean --all` removed the records. With inferred outputs, a file the task read and wrote stays out of the record when the run didn't create it and no record vouches for it, since it may be a source file: a tool that reads its outputs before it overwrites them still leaves another state's files behind where those outputs came from outside `vp run`, or where the file system gives no creation times. A tool that doesn't empty its output folder leaves them when it runs, and output globs archive them with the new result, as today. A result has a related bound. A tool that skips outputs without a state file, by comparing modification times for example, gives the runner no sign, and the archive of its run lacks an output that the runner never saw its configuration write, as it does today.
- **A file of the task that a result knows nothing about costs a run.** A result carries what its own run did to the files it met, and a result from an empty tree carries nothing. With a tool that empties its output folder and names its files by content hash, the first hit of a CI result in a worktree that holds an older build runs the task, and that run's result serves the later switches. So does the first switch back to a state that was built in an empty tree. With a tool that leaves the other files, a result names the files its run left, so a file with a new name costs one more run of each state whose result hasn't met it: two targets that write side by side settle after one run each. A folder per mode, or a task per mode, keeps the modes apart. A tool that lists its output folder and removes only the files of one kind looks as if it emptied the folder when the folder held no other file, so a hit of that run's result removes a recorded file of another kind that came later. A task without file tracking, with `input` and `output` both listed, has no sign that a tool listed a folder: its results tell that a folder was emptied only when the folder itself was removed. Arguments after the task's name belong to the task's identity, so two runs that differ in them aren't configurations of one task, and a hit of one never removes the other's files.
- **A tree whose outputs the store doesn't know keeps an incremental task's results local.** After a build outside `vp run`, `vp cache clean --all`, or an upgrade that changes the worktree records or the encoding of a task's configuration, each result of such a task is bound to its state files: unchanged inputs hit, and a switch back to an earlier state runs the task, as today. The run's summary names the state files. This lasts until they are deleted, a whole result is hit, or the task lists its outputs without `auto`. The same holds for a task that reads a generated file before it overwrites it in place.
- **State files are told by what a run did, with blind spots.** A tool that deletes its state file and writes it again looks as if it started from nothing. A file system without creation times leaves a first run's results bound, since nothing shows that the run created its state file. Windows keeps a file's creation time when the file is deleted and created again within 15 seconds, so a tool that checks its outputs, empties its folder and writes them again gets bound results in a tree the store doesn't know, once: the next run sees the file ids change. And a build that writes nothing in a tree the store doesn't know stores a result without files. With inputs that leave the state file out, that result is taken wherever the inputs match, until a run of the task makes build info of its own: a worktree without outputs gets none, as today, and a worktree whose outputs another task or a build outside `vp run` changed since keeps those.
- **After a failed run, results can depend on the files it left.** A compiler that writes its outputs and then reports an error leaves files that its next runs skip. Their results list those files until a successful run writes them again, and a worktree without them runs the task where it could have hit.
- **An incremental tool's snapshot spans every target of its configuration.** When an input's content picks the target and the tool carries state, the run for one target leaves the other's files unchanged, and its whole result holds them. A hit of that result brings the other target back as it was when the result was made. An env or an argument that picks the target gives each target its own configuration.
- **An incremental tool's archives grow to its whole output.** Each result of such a task holds every output in its configuration's record, where today it holds the files that one run wrote. A file the tool never removes, the output of a deleted source for example, stays in the archives as it stays on disk.
- **A result's metadata grows with its outputs.** It lists every file of its archive. 5,000 paths of 74 bytes on average take 409 KB in the local store, and 40 KB compressed in a remote entry, which each fetch of that entry returns.
- **Outputs that embed absolute paths cross worktrees.** Today a local hit restores what the same checkout wrote. A result from another worktree carries that worktree's paths, as a remote hit from CI does today.
- **One database serves every worktree of a repository.** SQLite can't use WAL mode on a network file system. A user whose home directory sits on one moves the store with `XDG_CACHE_HOME` or `VITE_CACHE_PATH`. A damaged database costs the whole store: the run deletes it and starts empty.
- **A run that can't write the user's cache directory loses its local cache.** A sandbox that keeps the home directory read-only is the common case. Each run there executes its tasks unless the remote cache has them. Letting the sandbox write `<cache>/projects` restores the local cache.
- **The local store has no size limit.** Age alone bounds it: a week of runs across every worktree, and each worktree's last state until that worktree goes idle. `vp cache clean` removes the results sooner.

### Measured request cost

These numbers come from an earlier client of this RFC that sent one key per fetch and kept results apart in partitions of the server, not by lineage in the key. They count the bytes and the stores of the two-phase lookup, and they overstate the fetches: that client sent one request per lineage and strong fingerprint where this one sends one request per lookup step. Nobody has measured this client yet.

The client on `main` (e0c872c1) and that client ran the same sequence of runs through a proxy that counted each request, over HTTP/1.1 on loopback. Today's client ran against the reference server, and the earlier client against the same server behind a test layer that kept each partition's records apart. The workspace has 4 packages and 8 tasks. Four tasks name their inputs and write a 48 KB output. Four have inferred inputs and read 101 files each, and an index entry carries each one's selector. A row is one `vp run` of all 8 tasks, and a new runner starts with an empty local store. Each cell reads today → the earlier client.

| Run                                            | Requests  | Fetches  | Stores  | Metadata KB   | Header KB    |
| ---------------------------------------------- | --------- | -------- | ------- | ------------- | ------------ |
| Default branch: first push, empty remote cache | 16 → 22   | 8 → 9    | 8 → 13  | 30.8 → 13.9   | 14.6 → 20.2  |
| Default branch: re-run, no change, new runner  | 12 → 17   | 8 → 13   | 0 → 0   | 19.7 → 10.4   | 5.0 → 5.7    |
| Default branch: push 2, one file changed       | 13 → 20   | 8 → 14   | 2 → 3   | 25.2 → 14.4   | 7.3 → 9.6    |
| Default branch: push 5, one file changed       | 13 → 20   | 8 → 14   | 2 → 3   | 33.4 → 18.8   | 7.3 → 9.6    |
| Pull request: first run, one file changed      | 13 → 25   | 8 → 19   | 2 → 3   | 36.2 → 20.8   | 7.5 → 11.3   |
| Pull request: re-run, no change, new runner    | 12 → 22   | 8 → 18   | 0 → 0   | 36.1 → 19.8   | 5.0 → 7.2    |
| Developer machine: default branch, empty store | 12 → 17   | 8 → 13   | 0 → 0   | 36.1 → 16.3   | 5.0 → 5.7    |
| Developer machine: one file changed locally    | 2 → 3     | 2 → 3    | 0 → 0   | 4.9 → 0.5     | 0.8 → 0.9    |
| Developer machine: run again, no change        | 0 → 0     | 0 → 0    | 0 → 0   | 0 → 0         | 0 → 0        |
| All 12 runs of the sequence                    | 132 → 211 | 82 → 150 | 20 → 31 | 320.1 → 170.3 | 74.5 → 100.6 |

Requests are fetches, stores and blob downloads together. Metadata is every request and response body except blobs. Both clients move the same blobs: 30 downloads and 1,416 KB of blob bytes over the sequence. With blobs and headers, the sequence moves 1,811 KB today and 1,687 KB here.

With several keys per fetch, a task with inferred inputs sends one index fetch and one probe after a local miss, whatever the number of lineages, where the earlier client sent one index fetch per lineage and one probe per strong fingerprint. A selector with its own record adds one fetch on a machine that doesn't hold it. A run on a machine with no earlier run of its tasks adds one manifest fetch, whether its lookups hit or miss, and one result fetch for each miss that the pre-run fingerprint doesn't explain.

- **Bodies shrink.** A fetch response holds the entries of one input state per key: today a key collects every input state of its task and a fetch returns them all, so the default branch's fetch responses grew from 11.0 KB at push 2 to 19.2 KB at push 5. The manifest fetch grows in its place, up to the N manifests that a lineage keeps: 1.5 KB after one run and 7.3 KB after five.
- **A cold hit of a task with inferred inputs takes two round trips in a row,** index and result, where today it takes one, and three when the selector has its own record. A run's first fetch goes alone, so its first lookup takes one more.
- **The mix decides the ratio.** Half of the sample's tasks have inferred inputs. A workspace with more of them sends more requests per task than this one.

## Alternatives considered

- **More entries per key.** It keeps one request per lookup. Slots still hold input states, so reach stays at N states for the whole repository.
- **Per-pull-request scopes on the server** ([vite-plus-remote-cache-cloudflare#16](https://github.com/voidzero-dev/vite-plus-remote-cache-cloudflare/issues/16)). The server would keep a scope per pull request, merge scopes on fetch, and expire them. This RFC keeps the scope in the client: a key ends in the writer's lineage, and a fetch names the keys of the lineages a run reads, so the server merges nothing and knows no pull request. The local cache uses the same lineages.
- **Trust classes that the server assigns.** The server would keep each store in a partition that its writer's token earns, `protected` for a push to a protected branch and `shared:<branch>` for a pull request, and a fetch would name the partitions it accepts. A pull request's job couldn't put a result where a default-branch build reads, whatever key it sends. It would protect against a writer who means harm, which this RFC's [security model](#security-model) leaves out. Every server would keep partitions and derive them from tokens, the protocol would carry the accepted partitions in each fetch and the partition in each entry, and other CI systems would need a mapping from their credentials to partitions. A repository that doesn't trust its pull requests' jobs keeps their uploads off. Partitions can come later for repositories that want pull request uploads without that trust.
- **A list of branches whose pushes store,** as today's registered branch. A push is as trusted as a pull request from the same branch, and both write that branch's lineage, so the list would refuse writers the design already trusts. Pushes to branches that nobody reads cost storage alone, and their entries go first when a namespace is full.
- **Two namespaces, one for pull requests.** Today's write policy would enforce the split: pull request uploads off in one namespace, on in the other. Each repository would configure two endpoints, and a wrong pairing would go unnoticed.
- **Signed results.** Runs on a protected branch would sign with a key that pull request jobs can't read, and readers would verify with a public key in the config. It works with any server and guards against writers who mean harm. Each repository would manage a key pair. It can come later, as partitions can.
- **Index entries that carry every selector.** An entry carries a selector of up to 2 KiB, which saves a cold machine a round trip and up to N requests per task. Past that bound the bytes outweigh the requests: a machine downloads the lists on each remote lookup, with the selectors it already holds, and a selector that several lineages list is stored once in each. Eight entries of the 13.4 KB `tsc --noEmit` selector in each of three lists would move 320 KB for one task. Measurements of selector sizes in real workspaces can move the bound.
- **Envs that tools ask for, in the selector.** Each env state would have its own key, with no limit of N. A task that names its inputs would then get a selector whenever its tool asks for an env, as `vite build` does, and the client would find that selector through the index. A client built that way sent 4 fetches for a cold hit of such a task on the default branch and 5 on a pull request, against one today, and stored a selector and an index entry for it.
- **Input glob hashes in the index key.** The weak fingerprint would then be the pre-run fingerprint, as in BuildXL. Nothing would change for a task that names its inputs, which reads no index. A task that also keeps inference on would pay what [Fingerprints](#fingerprints) lists: an index entry for each input state, and a shorter reach across branches.
- **The matched files in the remote result.** A cold miss would name the changed file, as today, and each result would carry about 19 bytes for every file its globs match.
- **Observations out of the remote result too.** They serve miss explanations alone, as the list of matched files does, and they too grow with every path. A task that names its inputs says where to look when its files change: its globs. A task with inferred inputs has no such list, so the name of the changed file is the one pointer a developer gets.
- **Lineage from commit ancestry.** It matches "the work a run builds on" better than branch names do. CI checkouts are shallow by default, so the client can't walk history there.
- **Results without a lineage.** A result's key would be its strong fingerprint alone, and every run would read every result. The default branch would reuse a merged pull request's results, and it would also restore outputs from toolchains the fingerprint can't see, as a pull request that upgrades Node.js produces.
- **An option that lets default-branch runs read pull requests' lineages.** A default-branch run after a merge would reuse the pull request's results when the merged files equal the ones the pull request built. A task whose selector changed in the pull request would still run: the new selector sits in the pull request's index, which the default branch doesn't read. The run would need the merged pull request's branch, and it would restore outputs from toolchains the fingerprint can't see. A merge queue whose runs stored their results would give the reuse with results built from the commit that lands, at the cost the next point names.
- **Repository-wide pull request results, as the default or as an option.** Every pull request and developer machine would read every pull request's results, and a stack of any depth would hit without copying. A toolchain change in one pull request would then reach every other pull request's worktree and developers' checkouts. Reading the results doesn't find them either: a lookup reaches a result through a selector that one of the run's own lineages lists. A task with inferred inputs that only pull requests run would still build once per pull request, unless every pull request also read and wrote one repository-wide index.
- **Finding a stack's chain in place of copying.** A run would read the lineage of every branch below it. A CI job knows its base and nothing below: on every run it would ask GitHub for the pull request of each base, with a token that can read pull requests. Copying keeps each run to the one base its environment names, for a small store per hit.
- **Merge queue runs that store.** A queue run could store under `/main`, so that the push after the merge hits. A group that fails never reaches the branch, so a group whose pull request changes the toolchain would leave results built by that toolchain where the default branch reads them. It could instead store under its commit, `/queue/<commit>`, for the push to that commit to read and copy to `/main`: one more kind of lineage, and a default-branch run that reads keys other than its own. Without either, the push after a merge runs the tasks the merged pull request changed, as in a repository without a merge queue.
- **The store inside the repository.** Under the common git directory, the store would live and die with the repository, and none of the build tools we surveyed keeps its cache there. Under the main worktree's `node_modules/.vite`, as [Turborepo](https://turborepo.dev/docs/crafting-your-repository/caching) does with `.turbo/cache`, a bare repository has no place for it. [Nx](https://nx.dev/docs/kb/change-cache-location) keeps one directory per workspace under the user's home, and this RFC does the same.
- **A fallback to the workspace when the cache directory can't be written.** Nx falls back to the checkout's own folder. A sandboxed run would keep its local cache, and the client would keep two locations and the rules to pick between them. `vp`'s other caches skip a failed write, and the task cache does the same.
- **A lineage that carries a merged pull request's selectors to the default branch.** Pull requests could write a second index entry to a lineage their target reads, or every run could index by the hash of its git tree. Either adds an index request to every task of every run, to save one run of the tasks whose selector changed, and only if default-branch runs read pull requests' results. A merge queue whose runs stored their results would give the same hit.
- **A lineage in the local store.** Each local result would carry the branch of the run that made it, and a run would read its own branch, its base and the default branch, as in the remote cache. A worktree cut from `main` would then miss the results that other worktrees built on their branches from the same files, which are most of the local builds. A developer machine runs one toolchain, and its builds never reach CI.
- **Blob names that the server computes or checks.** The server would hash each upload and refuse bytes that don't match their name, as Bazel's content-addressed storage does. It would guard against a writer that uploads the wrong bytes. Writers are trusted here, and the client checks each blob against its result before unpacking, so a wrong blob costs a miss and the next store replaces it.
- **Budgets by kind of writer.** The server would give pull requests' stores a share of the namespace and drop their records first, so that they can't push out the default branch's. Dropping the least recently used records keeps the default branch's results while its runs read them, and a namespace whose limits fit its traffic needs no share.
- **Wider file hashes.** 128 bits would add 8 bytes per observed path to every result, and a cryptographic hash would also slow each lookup. Nx and Turborepo key whole tasks by 64-bit hashes.
- **One key per fetch.** Each server would read one key per request, as today, and HTTP/2 would carry the requests of a lookup at once. A cold miss would take up to 3 + 3N requests, 27 at N = 8, against at most 4 here, and each would count on the server's bill. A fetch of several keys fails or succeeds as a whole, so it adds no partial failures.
- **Stores from pushes to any branch.** A workflow that runs on `push` would write as a pull request does. The server's write policy would need a third rule, and a pull request's run covers the same commits.
