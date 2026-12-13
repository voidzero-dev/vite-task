# RFC: Sharing the task cache across pull requests and worktrees

## Summary

`vp run` looks a task up in two phases, in the local cache and in the remote cache:

1. A **weak fingerprint**, computed before the task runs, finds the **selectors** that earlier runs recorded: the paths the task read.
2. Each selector, applied to the current workspace, gives a **strong fingerprint**. A result stored under that fingerprint is a hit.

A task that names its inputs has no selector to find: one fetch finds its result, as today.

A result's key covers the content of every file the task depends on, so the results of one task's different input states coexist. Two labels keep runs apart:

- **Lineage** is the branch a run belongs to. The client hashes it into the keys of selector lists, and it decides which lists the run reads and writes.
- **Trust class** says whose build a record is: `protected` for a push to a protected branch, `shared:<branch>` for a pull request of that branch, `queue:<commit>` for a merge queue run of that commit. The server derives it from the token of the run that stores a record and keeps each class in a partition of its own. It decides whose records a run accepts.

| Goal                                      | Outcome                                                                                                                                                                                  |
| ----------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| A pull request writes to the remote cache | Its later pushes and the pull requests stacked on it reuse those results. Other pull requests and default-branch runs don't.                                                             |
| Worktrees share the local cache           | One store per repository, holding the same records as the remote cache.                                                                                                                  |
| The server stays low-level                | It keeps its three endpoints and loses `secondary_key` and the `fallback` response. Keys remain opaque. It learns one thing about a record: the partition that its writer's token earns. |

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
- **Digests are 256 bits.** Keys live in a namespace many branches write to. File hashes stay at 64 bits. A false hit needs two versions of one file to collide while the task's other inputs match. A wider hash wouldn't guard against writers either: a writer can store a result under any key, and the trust class bounds what a `protected` run reads.

### Records

Each record's key is a digest of a domain tag, the cache version, the OS, the architecture, and the fields below. The server holds four kinds, each record in the partition of its writer's [trust class](#trust-class). The local store holds the first three, and its `last_runs` table stands in for the manifest:

| Record       | Key fields                | Value                                                                                                                   |
| ------------ | ------------------------- | ----------------------------------------------------------------------------------------------------------------------- |
| Index entry  | Lineage, weak fingerprint | A selector's digest, a timestamp, and the selector when it is small. A key keeps its newest N entries.                  |
| Selector     | The selector's digest     | A compressed selector too large for an index entry. It never changes, so a machine fetches it once.                     |
| Result       | Strong fingerprint        | Observations, the checks, what the run did to other configurations' files, stdout, duration, origin. Blob: the archive. |
| Run manifest | Lineage                   | For each task of one run: its identity, readable weak-fingerprint fields, pre-run fingerprint, selector, result.        |

- **Index entries are a hint.** They answer "which path sets should I try?". A missing entry costs a hit. It can't produce a wrong one: a result's key covers what every path holds, and the client checks the envs of the result it fetched.
- **An index entry carries a small selector.** A selector of at most 2 KiB compressed, about 250 paths, goes into each index entry that lists it and has no record of its own. A lookup has the selector as soon as it has the list, and a new path set costs one small store. A larger selector keeps its own record, because a lookup downloads its lists on every run, with the selectors the machine already holds: at 2 KiB a list of N entries stays under 16 KiB for each partition. Compressed, a selector takes 6 to 10 bytes per path. In this repository `oxlint`, `vitest run` and `vite build` read 37, 75 and 81 paths in a package of three files, which gives 370, 659 and 691 bytes, and `tsc --noEmit` reads 2,116 paths, which gives 13.4 KB. The client checks a carried selector against the digest its entry names, as it checks a fetched one. The bound is the writer's: a reader takes a carried selector of any size, so a later client can move the bound.
- **The local store keeps the list of files that matched the input globs.** A local result lists them with their hashes, so a miss names the file that changed. A remote result leaves the list out. It would add about 19 bytes after compression for every file a glob matches, whether the task reads the file or not: 101 KB for a glob that matches 5,469 files. A remote hit fills the list in from the workspace, whose files equal the ones the result came from.
- **The client keeps index entries distinct.** It adds an entry to its own lineage when neither that lineage's list nor the default branch's has the selector, or when a lookup of those lists wouldn't reach it. An entry counts as listed when it sits in `protected` or in the run's own partition. One that another partition alone holds is a candidate for the lookup, and the run stores its own: the runs that read this run's partition may not read that one. Every run reads the default branch's list, so a copy of an entry there would serve no reader. A key's N slots then hold N path sets, which change less often than file contents do. A run whose files predate a task's last N path sets on its base misses that task once.
- **A result's origin says who produced it:** branch, commit, and CI run, as the writer's client states them. The trust class comes from the server. `vp run -vv` can show both.
- **The run manifest is optional.** It serves [miss explanations](#miss-explanations-and-fallback-lookup).

### Lineage

A run's lineage is its branch. The run reads the index of its own branch, its base branch, and the default branch, in that order. It writes its own branch's index.

- **One list per branch.** A key keeps N entries. With one list for the repository, the selectors of twenty open pull requests would push out the default branch's, and a default-branch run with unchanged files would miss.
- **Branch names.** In CI the client takes them from the environment: the head and base branch of a pull request, the pushed branch, or the branch a merge queue targets. On a developer machine it reads the current and default branch from the repository's ref files, without running git, and the base from `gh stack`'s record when that lists the run's branch. A run with no branch, on a tag, a detached commit or outside a repository, reads and writes one lineage that such runs share, and reads the default branch's. A run that writes there prints a notice that names `cache.sharing.branch`: a CI system other than GitHub Actions sets the branch through it. Config can override the names.
- **Deep stacks.** A run that uses a selector its base's index lists and the default branch's doesn't adds that selector to its own lineage, and stores the result it restored again in its own partition ([Trust class](#trust-class)). For pull requests C on B on A, B's run copies the selectors and the results that A changed, and C finds them in B's index and B's partition.
- **A developer machine takes its base from `gh stack`.** Without a base, a worktree on C, stacked on B, reads C's and the default branch's indexes and names no `shared:B` in its fetches. It rebuilds what B's pull request built until C's own pull request has run and endorsed those results ([Trust class](#trust-class)). [`gh stack`](https://github.com/github/gh-stack) records its stacks in a JSON file named `gh-stack`. A stack names its trunk and lists its branches from bottom to top. A branch's base is the nearest branch below it whose pull request hasn't merged, or the trunk when there is none. An entry's `base` field holds a commit, so the order gives the name. Since 0.2.0 `gh stack` keeps one file in the common git directory, which every worktree shares. Earlier versions kept one in each worktree's git directory. The client reads the worktree's file, then the shared one, then the other worktrees' in the order of their names, and takes the first that lists the run's branch. It reads them without running git or `gh`, as it reads the ref files. A missing file, one that doesn't parse, or a `schemaVersion` other than 1 lists no branch, and a branch that no file lists has no base. `cache.sharing.baseBranch` overrides the files. A run in GitHub Actions doesn't read them: its pull request names the base. A stale record names a branch the run no longer builds on. The run then reads one index more and accepts what that branch's pull request stored, under the keys its own inputs give.
- **The server doesn't check lineage.** A writer can add entries to any lineage's list in its partition. A wrong entry costs a request and can't produce a wrong hit.

### Trust class

A record's trust class says whose build it is. The server keeps each class in a partition and names it: `protected`, `shared:<branch>` or `queue:<commit>`. A fourth class, `local`, exists in the local store alone.

| Run                                              | Its partition          | Accepts results from, in this order                      |
| ------------------------------------------------ | ---------------------- | -------------------------------------------------------- |
| Push to a protected branch                       | `protected`            | `protected`, `queue:<commit>`                            |
| The merge queue of a protected branch            | `queue:<commit>`       | `protected`, `queue:<commit>`                            |
| Any other run on a protected branch, or on a tag | None in a remote cache | `protected`                                              |
| Pull request                                     | `shared:<head>`        | `protected`, `shared:<head>`, `shared:<base>`            |
| A run on any other branch in GitHub Actions      | None in a remote cache | `protected`, `shared:<branch>`                           |
| Outside GitHub Actions, on a protected branch    | `local`                | `local`, `protected`                                     |
| Outside GitHub Actions, on any other branch      | `local`                | `local`, `protected`, `shared:<branch>`, `shared:<base>` |

The protected branches are the default branch and the ones config names. `<commit>` is the commit the run builds, from `GITHUB_SHA`. A run names `shared:<base>` when it has a base, and names a branch's `shared` partition only if the branch isn't protected: what a protected branch built is in `protected`.

- **Protected branches and tags restore what pushes to protected branches built.** What a run accepts follows its ref, whatever started the run. A scheduled or manual run on the default branch and a release run on a tag take no outputs from a pull request's job. This RFC calls the runs in the table's first three rows `protected` runs.
- **A run accepts `shared` results from the branches it reads.** A pull request restores what its own branch and its base stored, and nothing from an unrelated pull request. A job can store any archive under any key in its own partition, and a restore writes the archive's files into the worktree. Naming branches keeps a job's reach to its own pull request and the ones stacked on it.
- **A hit endorses the result.** A run that restores a result from a partition it names, other than `protected` and its own, stores that result again in its own partition: the value as fetched, and the blob's id in place of an upload. A pull request C stacked on B then finds in `shared:B` what B restored from A, so each run names one base and a stack of any depth still hits. Two runs endorse: a pull request that hits its base's partition, and a push that hits its commit's `queue` partition. A run endorses what it fetched and can store: a hit from the local store reads no remote record and stores none.
- **A merge queue run stores by commit.** GitHub's `merge_group` run builds the commit that its target branch is to move to, before the branch moves. It uses that branch as its lineage, and its results go to `queue:<commit>`. The push that moves the branch names the partition of its own commit, restores what the queue built, and stores the results again in `protected` with their index entries. No other run names a `queue` partition. A group that fails leaves results that no push arrives for.
- **Only a push to a protected branch produces `protected` results.** An event such as `pull_request_target` runs on the default branch's ref and can build a pull request's code, so the ref alone doesn't make a result `protected`. A merge group's commit isn't on the branch when the queue builds it, so its results wait in `queue:<commit>` for the push.
- **Outside GitHub Actions the branch decides.** Nothing tells the client what started such a run, a developer's build or a job of another CI system, so a run on a protected branch accepts `protected` records alone from a remote cache, as a scheduled run there does. On another branch it accepts what a pull request of that branch does. Its own results are `local`: the local store keeps them apart from what it fetched, and a run on the same machine accepts them on any branch. A remote cache gives what such a run stores the partition of its credentials.
- **The server assigns the partition.** It verifies the token of each store, as it does today to decide whether the run may write, and keeps the record in the partition that token earns: `protected` for a push to a registered branch, `shared:<branch>` for a pull request, from the token's `head_ref`, and `queue:<commit>` for a run of a registered branch's merge queue, from the token's `sha`. A fetch names the partitions it accepts, and the server answers from those alone. A pull request's job can't place a record where a `protected` run reads, or in another branch's partition, whatever its client or its environment claims.
- **The partition covers every record.** A run reads the index entries, selectors, manifests and results of the partitions it names. A key keeps its newest N entries in each partition, so stores from one pull request can't push out the default branch's or another pull request's.
- **A client stores from the runs the server's write policy accepts.** On the reference server those are pushes to the registered branch, runs of its merge queue, and pull requests. A scheduled or manual run, a run on a tag, a push to another branch and a developer machine read the remote cache and keep their results in the local store, a CI run's under `shared:<branch>`. A scheduled run on the default branch hits what the last push built.
- **A pull request from a fork reads and doesn't store.** GitHub gives its job no token, and the reference server serves reads without one.
- **Config can name more protected branches,** such as release branches. A run on one accepts `protected` records alone. Its pushes store `protected` records once the server registers the branch too.
- **A server without partitions gets no pull request stores.** Against a version 1 server the client stores from pushes to the registered branch alone, reads every entry as `protected`, and endorses nothing. [Compatibility](#compatibility) says what that leaves open.

### Differences from BuildXL

BuildXL's [two-phase lookup](https://github.com/microsoft/BuildXL/blob/main/Documentation/Wiki/Advanced-Features/Two-Phase-Cache-Lookup.md) uses the same split: weak fingerprint, path set, strong fingerprint. Its `GetSelectors` call returns pairs of a path set and a digest of the observations, one pair per stored state. The client compares digests on its side and asks for one result.

This design lists path sets without observation digests. The server keeps the newest N entries of a key, and a list with one entry per state would reach back N states, as the cache does today. The cost is a request for each candidate selector that returns `404` when no result exists.

BuildXL's weak fingerprint covers a step's declared input files with their contents, and it keys the selector lists. Here the pre-run fingerprint covers them, and the weak fingerprint, which keys the lists, leaves file content out. A list then holds a task's path sets across its input states.

## Server API

```text
POST {endpoint}/fetch    { key: bytes, accept: [string] }        the partitions to answer from
  200  { kind: "exact", entries: [{ value: bytes, blob_id: string | null, class: string }] }
       partitions in the order `accept` names them, newest first within one, at most N of each
  404

POST {endpoint}/store    multipart: metadata { key: bytes, value: bytes, blob_id?: string }, optional blob
  200                                              the token decides the entry's partition
  404                                              `blob_id` names no blob the server holds

GET  {endpoint}/blob/{blob_id}
  200  raw bytes

Every request and response:  VP-Remote-Cache-Protocol: 2
```

- **Semantics.** A store adds an entry to its key, in the partition its token earns. A key keeps its newest N entries in each partition, and each entry expires after the namespace's retention. Keys, values and blobs are opaque. N is a setting of the namespace, 8 by default on the reference server.
- **Partitions.** A fetch names the partitions it accepts in `accept`: `protected`, `shared:<branch>` or `queue:<commit>`. Without the field the server answers from `protected` alone, so a client that names no partition never reads a pull request's record. A server skips a name it doesn't know. Each entry states its partition's name in `class`.
- **The client checks the answer.** It keeps an entry only if `class` names a partition its fetch accepts. It puts the entries in the order of `accept`, and skips an entry whose `class` it can't read.
- **A store can share a blob.** Its metadata names a `blob_id` that a fetch returned, and it has no blob part. The new entry shares that blob, and the server keeps the blob for as long as the new entry. The server answers `404` when it holds no such blob. An endorsement stores that way, so a result that moves to another partition uploads no archive. Naming an id grants nothing: a client that holds the id can download the blob and upload it again.
- **Changes from today.** `secondary_key` leaves both requests, and the `fallback` response leaves fetch. A fetch response keeps `kind: "exact"` beside `entries`: a version 1 client refuses a response without it, and a version 2 client reads the entries with or without it. Keys shrink from up to 16 KiB to 32 bytes. Fetch gains `accept` in its request and `class` in each entry, and a store's metadata gains `blob_id`. Every request and every response gains the `VP-Remote-Cache-Protocol` header.
- **Protocol version.** The server states the version of this API that it implements, an integer, in `VP-Remote-Cache-Protocol`. This RFC is version 2: these endpoints, with partitions and the write policy of [Server changes](#server-changes). A server that sends no header is version 1, today's. A later change to the API raises the number.
- **The client states its version too,** in the same header on every request, `GET /blob` included, whatever shape the request body has. A request without it comes from a client of version 1. A server can use it to answer each client in a shape that client reads, and to see which versions still call before it drops one. The client sets the value, so the server never grants or refuses access by it. Config can't set the header.
- **Fields a peer doesn't know.** From version 2 on, a server ignores the request fields it doesn't know, in a fetch and in a store's metadata, and a client ignores the response fields it doesn't know. A later version adds a field without a refused request on either side. Each new field comes with a new version number, so the version in a response says which fields the server acted on: a client that sent a later version's field reads the answer by the rules of the version the server states. A new field is designed so that an answer without it is the cautious one, as a fetch without `accept` reads `protected` alone.
- **A version 1 server gets version 1 requests.** The client sends a version 2 request first. When the answer is `400` without `VP-Remote-Cache-Protocol`, it sends the request again in version 1's shape: an empty `secondary_key` and no `accept`. An answer to that without the header says the server is version 1, and the client keeps that shape for the rest of the run. The first fetch to an endpoint goes alone and the others follow its answer, so a run spends one request on finding out. `accept` is the last field to cost a repeated request: today's reference server refuses a field it doesn't know, and a version 2 server ignores it. A store that shares a blob has no version 1 shape: the client sends it to a version 2 server alone.
- **Server requirements.** An object store that lists a prefix newest first and expires objects can implement all three endpoints, with one prefix per partition. It needs no second index and no transaction across keys. It must derive a writer's partition from its token or credential, and keep a shared blob for as long as an entry names it: a copy of the object does that.
- **The client can't ask for N or the retention.** It assumes the reference server's defaults, 8 entries and 7 days, unless config names the namespace's values.

## Client workflow

### Lookup

1. Compute the weak fingerprint, hash the files matching the input globs, and derive the pre-run fingerprint.
2. **Local store.** Read the index for the weak fingerprint. For each selector, hash its paths and compute the strong fingerprint. Read the results of each class the run accepts, in the order of [Trust class](#trust-class), and take the first whose checks pass and that fits the files in the worktree: the envs its tools asked for have the recorded values, the self-written paths are unchanged, and [Restoring outputs](#restoring-outputs) gives no reason to run the task. Then restore the outputs.
3. **Remote cache,** after a local miss, when the run reads it:
   - Fetch the index of each lineage, in parallel.
   - In parallel with those, probe the remote results for the strong fingerprints step 2 computed. A developer machine that pulled new commits hits here in one round trip.
   - Take the selectors the machine doesn't have from the index entries that carry them, fetch the others, and compute their strong fingerprints.
   - Probe the results: one request per strong fingerprint, naming the partitions the run accepts. The entries come back in that order, `protected` first.
   - Take the first entry whose checks pass, download the blob, and check its file list against the worktree as step 2 does. Restore the outputs, and record the selector and the result in the local store, the result under the partition the server stated.
4. With no match, run the task.

A task without inference reads no index in either store. Its one candidate is the empty selector, so step 3 is one fetch, hit or miss.

A lookup tries at most N selectors in each store. In the local store those are the selector of this worktree's last run of the task and the most recently used. In the remote cache the lineages take turns, the run's own first, then its base, then the default branch, and each gives its newest selector that isn't a candidate yet. A branch's own selectors keep their turns however many newer ones the default branch lists. A cold miss makes at most 3 index fetches, N selector fetches and 2N probes: N for the selectors the machine holds and N for the ones the remote cache gave it. A selector that an index entry carries needs no fetch.

One lookup hashes a file once. Candidate selectors of a task overlap, so the lookup keeps a path-to-hash table. The table starts with the files that matched the input globs, which the pre-run fingerprint hashed. The checks of each candidate result and the reason for a miss read the same table. It ends with the lookup: the task may write a path it read, and so may the tasks that run next to it, so the fingerprint after the run hashes its inputs again, as today.

### After a task runs

- **Local store.** Record the selector, an index entry and the result, with the files that matched the input globs, and name them as this worktree's last run of the task.
- **Remote cache,** when the run writes to it: store the result with its blob. Store an index entry in the run's own lineage when neither that lineage nor the default branch lists the selector in `protected` or in the run's own partition, or when a lookup wouldn't reach it: the lists name it past the N candidates, or the remote cache no longer has it. The new entry is the lineage's newest, so the next lookup tries it first. A selector too large for the entry is stored under its own key first, with every entry that names it, so a selector lasts as long as an entry that names it. A task without inference stores the result alone.
- **After a remote hit:** the same rule decides. A hit through a selector that the base's index lists and the default branch's doesn't adds the selector to the run's own lineage, as a run of the task would. So does a hit through a selector the machine held, when a lookup on a machine without it wouldn't reach it, and a hit through an entry that the merge queue's partition alone holds.
- **After a remote hit that the run endorses:** store the result again under the same key, with the value as fetched and the blob's id in place of the archive ([Trust class](#trust-class)). The store runs in the background with the index entries. One that fails is logged, and the run then stores no manifest.
- **At the end of the run:** store one run manifest, if the run stored a result: one that a task built, or one it endorsed.

A task that ran costs one store, as today, and one more small one when its path set is new to its branch and to the default branch: the index entry. A selector too large for the entry adds a second. A hit from the local store, from `protected` or from the run's own partition stores nothing, as today. A hit in a stack, from the base's partition, and a hit of a push, from its merge queue's partition, each store the result again without its archive, and the index entry when `protected` and the run's own partition lack it. A selector that a lookup wouldn't reach adds an index entry to a run and to a hit.

### Restoring outputs

A hit unpacks its result's archive over the worktree. With a result for each input state, unpacking alone leaves the files of another state behind: after a build of state B, a hit for state A puts A's files next to B's. A run of a tool that empties its output folder leaves A's alone.

The local store keeps, for each worktree, the files that each configuration put there, each with its size and modification time. A configuration is a weak fingerprint together with the envs that the run's tools asked for: everything a result depends on except the content of its inputs. Results are shared by configuration, so the records are too. Two tasks that run one command share a record, and a task that builds one of two targets by an env has a record for each. A hit first removes the files of its configuration's record that its result doesn't have, so a result has to hold every output that its run left. The records describe the worktree and name no result, so they outlive the results: `vp cache clean` and a new cache version leave them (see [Layout](#layout)).

- **After a run,** the configuration's record holds the files the run wrote and the files of the record that the run left unchanged. With output globs, the files it wrote are the matches that are new or changed since the task started. With inferred outputs, they are the tracked writes, without a file the task also read: a formatter rewrites source files, and those are never the runner's to remove. The record marks the files that a failed run wrote, until a successful run writes them again. It also notes the files the run both read and wrote, each as the run left it.
- **A result's archive holds its configuration's outputs as the run left them.** With output globs, those are the files the globs match. With inferred outputs, they are the files the run wrote, and the files that earlier successful runs and hits of the same configuration put there and that this run left unchanged. `tsc --incremental` rewrites the outputs whose sources changed and leaves the rest, and a restore of that run's result needs both. A tool that empties its output folder removed the old files itself, so its archive holds none of them.
- **An archive takes no file from another configuration's record.** The other target of the task, or the outputs of the command the task had before, were in the worktree when the run started. The run didn't make them, and a restore that brought them back would replace a newer build of the other target.
- **A file that a run read and wrote may carry state.** A compiler's build info tells its next run which outputs to skip. The runner sees neither the skipping nor the outputs the file stands for. A file the run created carried nothing in: `tsc --incremental` in a fresh checkout looks for its build info, finds none, and writes every output. The runner takes a file as created by the run when its creation time is later than a reference taken before the task started, or when a record held the path before the run and the file was gone then or has another id now, as after a delete and a new write. A file that a rename put in place counts only in a folder the run created. Every other file the run read and wrote is a state file, and so is a known state file that the run read and left alone.
- **A result is whole when the records cover what its state files stand for.** For each state file, a configuration of the task must have left it as the run found it, with a record that is complete and whose files are all unchanged. The archive rule above then carries in the outputs the tool skipped. For a state file that another configuration left, the run must also have rewritten or removed every file of that configuration's record, because the archive takes none of them. A result is whole too when the task's `output` globs match every file the run wrote and every file its record held: the archive holds all that the globs match. A whole result's archive also takes a state file that the run read and left alone, so a restore brings the build info that describes the outputs.
- **Any other result of a run with state files is bound to its tree.** The records don't cover what the tool skipped: the tool built the tree outside `vp run`, another task rewrote an output, someone edited one, the outputs came with a copied tree, or `vp cache clean --all` removed the records and left the compiler's files. A lookup takes such a result only where each of its state files is there with the recorded content. There the tool would find everything up to date, and a run would write nothing new. The hit unpacks what the run wrote and removes nothing. The result stays in the local store and is never uploaded. A record becomes complete again with a hit of a whole result, or with a run that creates its state files. The run's summary says that the result is cached for this worktree only, and `vp run --last-details` names the state files and the two ways out: delete them once if the task can rebuild them, or list the task's outputs in `output`.
- **A whole result is used only where it fits the state in the worktree.** A state file of the result that the archive doesn't hold must be missing or have the recorded content. When the worktree's record of the configuration knows a state file that is on disk, the result has to restore it, list it, or name it as an input. A build that found everything up to date right after `vp cache clean --all` wrote nothing, so its result holds no file and knows no state. Next to build info that a later run wrote, a hit of it would remove the outputs and leave build info that calls them up to date. So the task runs.
- **A result names the files of a failed run that its run left in place.** The record can't tell a log that a failed run left from an output that a compiler wrote before it reported an error and that its next run skips. An archive that held such a file would bring a failed run's log into other worktrees, and an archive without it would restore half a build. So the archive leaves the file out, and the result lists it with its content hash, as one of its [checks](#fingerprints). A lookup takes the result only where every listed file is there with that content, and the hit leaves those files. Elsewhere the task runs.
- **After a hit,** the record holds every file of the archive. A file that the result lists as left in place gets no entry from the hit: the lookup checked its content, and this worktree may never have built it. An entry the record already had for it stays as it was. A file that was there before the restore and that no record of the task held enters the record as one to keep: no hit removes it, and a run that leaves it unchanged carries it into its archive. The archive of a task with output globs holds every file they matched, a hand-made one too, and outputs that a copied tree brought along belong to the build as much as the ones a restore creates.
- **Before a hit unpacks,** it removes the files of its configuration's record that its archive lacks, a failed run's too, then the folders this leaves empty. It keeps a file that changed since the record took it, a file that was there before a hit restored it, a file the result names as an input or lists as left in place, and a file the task's `output` config no longer covers. If a file can't be removed, the restore fails, as when the archive can't be unpacked.
- **A result tells what its run did to the other configurations' files.** A task's configurations are the ones that ran under its name in the worktree. Before a run starts, the runner notes which files of the other configurations are as recorded. After the run, each folder that directly held some of them tells one of two things. The run removed at least one and left none as it was: it cleans the folder, as each mode of a build tool empties the output folder they all write to. Or it left at least one as it was: it spares the folder. A file that the run rewrote tells nothing: two targets may write one common file. Files in the folders below need a note of their own. The result carries these notes, so they hold for one input state: a config file that turns the tool's cleaning off gives results that spare.
- **A hit does to the other configurations' files what the run of its result did.** It removes them from a folder the result marks as cleaned, and leaves them in a folder marked as spared. In a folder the result has no note for, it leaves them if the archive holds no file directly in that folder: a build of the server keeps the client's folder. If the archive does write into that folder, nothing tells whether a run would remove them. The lookup then passes the result over and the task runs. That run sees the files, and its result takes the place of the one without a note. A result from an empty tree, as CI makes them, carries no notes: the first time one meets another configuration's files in the folder it writes to, the task runs once.

A file that the runner never saw the task write stays where it is: [Costs and risks](#costs-and-risks) lists the cases.

`output: []` turns restoring off, as today. Its result holds no files: a hit skips the task and writes nothing, and its configuration's record holds no files, so the hit removes none either. Files that such a task writes anyway stay as its last run in the worktree left them.

### Walkthrough

`@acme/ui` has `build: tsdown`. The build reads `src/index.ts` and `src/button.tsx`. Its selectors are small, so each is stored inside its index entry.

| Run                                                           | Index read                  | Result                                                       | Stored                                                       |
| ------------------------------------------------------------- | --------------------------- | ------------------------------------------------------------ | ------------------------------------------------------------ |
| Push to `main`                                                | `main`: empty               | Miss, runs                                                   | Selector S1, index `main` → S1, `protected` result           |
| PR `feat` edits `button.tsx`                                  | `feat`: empty, `main` → S1  | S1's fingerprint has no result. Miss, runs                   | Result in `shared:feat`                                      |
| `feat`, second push, edits `README.md`                        | `main` → S1                 | Same fingerprint. Hit from `shared:feat`                     | Nothing                                                      |
| PR `other` on `main` makes the same edit to `button.tsx`      | `other`: empty, `main` → S1 | Its fetch names `protected` and `shared:other`. Miss, runs   | Result in `shared:other`                                     |
| PR `feat-2` on `feat` adds `card.tsx` and imports it          | `main` → S1                 | `index.ts` changed. Miss, runs, and the run reads `card.tsx` | Selector S2, index `feat-2` → S2, result in `shared:feat-2`  |
| `feat-2`, a task whose path set `feat` changed                | `feat` → its selector       | Hit from `shared:feat`                                       | The result again in `shared:feat-2`, index entry in `feat-2` |
| `feat` merges, push to `main`                                 | `main` → S1                 | No `protected` result for the merged files. Miss, runs       | `protected` result                                           |
| PR `fix` on `main`, opened after the merge, edits `README.md` | `fix`: empty, `main` → S1   | Same fingerprint as the push. Hit from `protected`           | Nothing                                                      |
| New worktree on `feat`, after a build in another one          | Local index → S1            | Hit from the local store, no request                         | Nothing                                                      |

With a merge queue, the queue's run does the build in the "`feat` merges" row and stores it in `queue:<commit>`. The push that moves `main` to that commit hits it and stores the result again in `protected`.

## Local cache

- **One store per repository, in the user's cache directory.** `vp` keeps one directory per project under its cache directory, `~/.cache/vite-plus` by default. It names the directory from the path of the repository's common git directory, which every worktree resolves to the same path. A workspace outside a git repository gets a directory named from its root. The task cache takes one subdirectory of the project's directory, and other tools can take their own, as Rolldown's cache may.
- **Nothing stays in the checkout.** `node_modules/.vite/task-cache` goes away. The store keeps each worktree's last run of each task, so a miss compares against the run the developer made in this checkout.
- **The same records.** Index entries, selectors and results, with one lineage. The local index keeps entries until they pass the age limit, and a lookup tries N of them. A local result also lists the files that matched the input globs.
- **Archives are immutable.** A second input state adds an archive and leaves the first. [Limits](#limits) says when the store removes them.
- **`VITE_CACHE_PATH` names the store's folder.** Worktrees that name the same folder share results.
- **A run that can't write the store runs without a local cache.** It prints one notice, executes its tasks, and still uses the remote cache. It saves no summary for `vp run --last-details`. `vp`'s other caches skip a failed write the same way.
- **The class applies here too.** The local store keeps a result under the class of its run, `local` outside GitHub Actions, or under the partition the server stated for a remote hit, with its branch or commit. A run on another branch that shares the store doesn't take a `shared` result of this one, and a `protected` run on a self-hosted runner skips them all.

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

| Table            | Key                                                                                      | Value                                                             |
| ---------------- | ---------------------------------------------------------------------------------------- | ----------------------------------------------------------------- |
| `index_entries`  | Weak fingerprint, selector digest                                                        | Created and last-used times                                       |
| `selectors`      | Selector digest                                                                          | The compressed selector                                           |
| `results`        | Strong fingerprint, trust class with its branch or commit, a digest of the result's envs | The result, created and last-used times                           |
| `last_runs`      | Worktree, task identity                                                                  | The run's weak-fingerprint fields, selector digest and result key |
| `last_summaries` | Worktree                                                                                 | The last run's summary, for `vp run --last-details`               |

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
- **An archive lands before its result's row.** The run writes the archive under a temporary name, renames it, then inserts the row. Removal goes the other way: the row first, then the archive. A restore that finds its archive gone runs the task.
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

Under this RFC a remote miss is a `404` on a strong fingerprint, or entries whose envs differ from the current ones. Those entries name the env that changed. After a `404` no entry under the same key remains to compare with, so cold machines also lose file-level reasons such as `'src/button.tsx' modified`. The run manifest covers both losses, with one exception: for a file that an input glob matched, it says that those files changed and can't name one.

### The run manifest

A run that writes to the remote cache stores one manifest at its end, keyed by lineage, if it stored a result: one that a task built, or one it [endorsed](#trust-class). The manifest lists the tasks that ran and the ones that hit. A run that stored no result built no state and stores none. The server keeps the newest N per lineage in each partition.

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

A lookup makes more requests than today's fetch and download. A hit of a task with inferred inputs and one candidate selector takes 3 to 5 on a cold CI machine when an index entry carries the selector and 4 to 6 when the selector has its own record, and 3 to 4 on a developer machine that holds the selector. A task that names its inputs takes one fetch, hit or miss, and a download on a hit, as today. A cold miss of a task with inferred inputs tries every candidate, at most 3 + 3N requests: 27 at N = 8, against one today. A lookup sends its requests in parallel, and so do the other tasks that start with it. The server's endpoints don't change. The client changes how it connects for one of them and caps how many it sends at once:

| Requests                  | Today           | With this RFC                                                     |
| ------------------------- | --------------- | ----------------------------------------------------------------- |
| `fetch`                   | Pooled HTTP/1.1 | One HTTP/2 connection per endpoint, at most 16 requests in flight |
| `store` and blob download | Pooled HTTP/1.1 | Pooled HTTP/1.1                                                   |

- **Fetches share one HTTP/2 connection.** Index, selector and result fetches are small. On HTTP/1.1 each fetch in flight needs its own connection, and a CI job starts with none, so a burst of lookups pays one TLS handshake per connection. Multiplexed, the burst pays one.
- **The first fetch to an endpoint goes alone.** The others wait for its answer. It opens the connection they share, where a burst that found none open would open one per fetch, and its answer states the server's version.
- **At most 16 fetches are in flight per endpoint.** Today the client caps uploads alone, and an HTTP/2 connection carries any number of requests at once. The reference server admits 32 reads per isolate and holds the rest for up to 10 seconds, which is also the client's fetch timeout. Four tasks that look up together, the default concurrency, can send that many.
- **Stores and blob downloads stay on pooled HTTP/1.1 connections.** The client moved every request to HTTP/1.1 in [vite-task#1016](https://github.com/voidzero-dev/vite-task/pull/1016), after a shared HTTP/2 connection stalled for 31 seconds alongside a failing upload and 28 fetches failed at once. Large bodies stay off the connection the fetches use.
- **The rest of that change stays:** the 10-second fetch timeout, the retries, the cap of 4 concurrent uploads, and the outage breakers. The HTTP/2 connection sends keep-alive pings, so a stalled connection closes and the retry opens another. A fetch that still fails is a miss.
- **Servers need no change.** The client negotiates HTTP/2 per connection and falls back to HTTP/1.1 where the server doesn't offer it.
- **Cost:** the client takes back the HTTP/2 dependency that [vite-task#1016](https://github.com/voidzero-dev/vite-task/pull/1016) dropped. Nobody has measured the gain.

## Server changes

| Change                                                                                                     | Needed for                                              |
| ---------------------------------------------------------------------------------------------------------- | ------------------------------------------------------- |
| Keep each entry in the partition its writer's token earns, and answer a fetch from the partitions it names | Trust class                                             |
| Accept pull requests from the same repository whatever their base                                          | Stacked pull requests writing                           |
| Accept `merge_group` runs whose queue targets the registered branch                                        | Merge queue runs writing `queue:<commit>` results       |
| Take a store that names a `blob_id` in place of a blob                                                     | Endorsing a result without uploading its archive again  |
| Register more than one protected branch                                                                    | Pushes to release branches storing `protected` records  |
| Operators turn on pull request uploads and raise the entry limit                                           | Pull requests writing. A key now holds one input state. |
| Make `secondary_key` optional, then remove associations                                                    | Removing fallback                                       |
| Ignore the request fields it doesn't know                                                                  | Later versions adding fields without a refused request  |
| Send `VP-Remote-Cache-Protocol: 2` on every response                                                       | The client's notice about an old server                 |

Partitions, shared blobs and the two acceptance rules are code changes: to where an entry lives, to what a store carries, and to the write policy. The header ships with them, with requests that lack `secondary_key` accepted, and with unknown request fields ignored: a server that states version 2 does all six. For `merge_group`, the server checks the token's `event_name` and that `ref` is a queue branch of the registered branch (`refs/heads/gh-readonly-queue/<branch>/*`).

**Partitions.** The write policy verifies each store's token already, and today it drops what it learned once the store is admitted. The server keeps it and files the entry by it: under `protected` for a push to a registered branch, under `shared:` and the token's `head_ref` for a pull request, and under `queue:` and the token's `sha` for a run of a registered branch's merge queue. A merge queue run is no `protected` writer: its entries reach `protected` when the push to its commit stores them again. The partition sits beside the key in where an entry lives, so each partition keeps its own newest N entries of a key. A fetch reads the partitions its `accept` field names, and `protected` alone without the field. A server that authenticates stores another way maps each credential to a partition. The `shared` partitions can take key and byte limits of their own, so pull requests can't fill the namespace and block the default branch's stores.

**Shared blobs.** A store that names a `blob_id` adds an entry that points at a blob the server already holds. The server keeps a blob until the last entry that names it expires: it counts those entries, or it copies the object.

## Compatibility

Every key carries the cache version, so old and new clients share no entries and nothing migrates. The endpoints keep their shape, so each pairing of client and server works:

|            | Old server                                                                                                                                          | New server                                                                                          |
| ---------- | --------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------- |
| Old client | Today                                                                                                                                               | Hits as today, from `protected` records alone. A cold miss loses the reason that fallback supplied. |
| New client | Works, with a notice. Pushes to the registered branch store. Pull requests and merge queue runs read and don't store, and no run endorses a result. | This RFC                                                                                            |

- **The table's store rules are those of the GitHub Actions token.** A custom `Authorization` header in `cache.remote.headers` turns that token off. A run with one sends every store to either server, and the server's policy for that credential decides, as today.
- **A version 2 server answers a fetch in the shape a version 1 client reads.** The response keeps `kind: "exact"`, which that client requires, and the client ignores each entry's `class`.
- **Pull request uploads turn on with the server's upgrade.** A version 2 server answers a client that names no partition from `protected` alone. An old client's default-branch build can't restore what a pull request stored, the problem in [vite-plus-remote-cache-cloudflare#42](https://github.com/voidzero-dev/vite-plus-remote-cache-cloudflare/issues/42), so a repository upgrades its clients in any order.
- **A version 1 server with pull request uploads on stays as exposed as today.** It can't tell a reader who stored an entry, so the client reads every entry as `protected`. The client stores no pull request's result there and endorses none, and a job that calls the API itself still can.
- **The server keeps its 16 KiB key limit while old clients remain.** New keys are 32 bytes. Old clients send whole keys.
- **The client picks a request's shape by the server's version.** A version 2 server gets requests without `secondary_key`. A version 1 server gets the field empty, which today's reference server accepts, no `accept`, and never a `blob_id`.
- **A new client says when its server is old.** A version 1 server sends no `VP-Remote-Cache-Protocol`. It refuses the run's first request, and its answer to the repeated one gives it away, the `404` of a server that holds nothing included. A run that got such an answer prints a notice below its summary, once: the server's version, the version the client expects, and what the gap costs. An error status without the header can come from a proxy in front of the server, so it doesn't count. A run that sends no request, such as one with only local hits, prints nothing.

## Changes to existing behaviour

- The cache version goes up. Local and remote caches start empty.
- Results move from each workspace's `node_modules/.vite/task-cache` to one store per repository in the user's cache directory. `vp cache clean` clears it for every worktree, and removing `node_modules` no longer does. `vp cache clean` keeps the record of the files that tasks put into each worktree, and `vp cache clean --all` removes that too.
- A run that can't write the user's cache directory runs without a local cache and prints a notice. Today the cache sits in the workspace, which such a run can write.
- Running `vp run` in a second worktree hits results the first worktree produced.
- A local miss no longer deletes the previous state's result.
- A hit removes the files that its configuration wrote into the worktree on another input state and that the restored result doesn't have. Today a hit unpacks over what is there.
- The result of a task with inferred outputs also holds the outputs that an earlier successful run or hit of the same configuration put into the worktree and that its own run left unchanged. Today it holds the files its run wrote.
- A result made next to files that an earlier failed run left is used only where those files are there unchanged, and the task runs elsewhere. Today such a result is used anywhere.
- A hit removes another mode's files from a shared output folder only when the run that made its result removed them. A result from an empty tree that meets such files in the folder it writes to runs the task once. Today a hit unpacks over what is there.
- The result of an incremental run whose earlier outputs the store doesn't know, as in a tree built outside `vp run`, is used only next to the build info its run left, and isn't uploaded. The run's summary says so. Today such a result is used anywhere and restores the files of one run.
- A task with `output: []` that still writes files can hit a state other than its last run in the checkout. The files it wrote then come from that last run. Today a local hit is the last run's state, and a remote hit leaves the files as they are, as it does here.
- On a cold machine, a miss's reason comes from the run manifest. The task doesn't wait for it: a reason that arrives after the task started appears in the full summary alone, and the run waits up to 300 ms for such reasons once its tasks are done.
- On a cold machine, a miss caused by a file that an input glob matched says that those files changed, without naming one. A machine that ran the task before names the file, as today.
- A default-branch run after a merge still runs the tasks the pull request changed, unless a merge queue built that commit.
- A pull request's run stores to the remote cache where the server states version 2. Against today's server it reads and doesn't store, also in a namespace that has pull request uploads on.
- A pull request restores what protected branches, its own branch and its base branch stored. In a namespace that takes pull request uploads today, it no longer restores what an unrelated pull request stored.
- On a runner that keeps the local store between runs, a scheduled or manual run on the default branch no longer hits the results that earlier scheduled or manual runs produced.
- The client sends `fetch` requests over one HTTP/2 connection, at most 16 at a time. Stores and blob downloads stay on HTTP/1.1.

## Costs and risks

- **A miss hashes every path of its candidate selectors.** Today validation stops at the first changed file, and a strong fingerprint needs every path. The reason for the miss reads the lookup's table, and the fingerprint after the run hashes the task's inputs again, as today. So a miss reads each input twice. Today's reads each once, and a second time the ones it checked before it found a changed one. In the implementation, one file that two tasks read is hashed 2, 2, 4 and 2 times over the input states A, A, B and B, as today. A task with several candidate selectors also hashes the paths that only the other selectors name.
- **A lookup makes more requests.** A [measured sequence of runs](#measured-request-cost) sent 1.6 times the requests it sends today, 211 against 132, with 47% fewer metadata bytes and the same blob bytes. Of its 150 fetches, 19 explain misses. A cold hit of a task with inferred inputs takes 3 to 6 requests with one candidate selector, against two today, and a cold miss takes up to 27, against one. [Client HTTP changes](#client-http-changes) caps the fetches in flight. The reference server reads one object for each entry of a fetched key. A [batch endpoint](#alternatives-considered) can cut the count later.
- **The key count grows, and a full namespace rejects stores.** Today a namespace holds about one key per task. Here each input state of each task is a key, and so is each selector with a record of its own, each index list and each lineage's manifest. An endorsed result adds an entry, which shares its blob. The reference server counts keys against a limit, 20,000 by default, and past it rejects every store that adds a key, the default branch's included. Past the byte limit it rejects every store. Operators raise the limits or shorten the retention, and a server can cap the `shared` partitions below the namespace's limits.
- **A `shared` reader trusts the writers of the partitions it names.** A pull request's job can store any result in its own partition, with any archive, and the server takes it. The runs that restore from it are that pull request's later runs, the pull requests stacked on it, and developer machines on those branches, and a restore writes the archive's files into the worktree. An endorsement passes a result up a stack: a result that A stored reaches C once B's run restored it. The repository gives the code a pull request's job runs, dependencies included, the trust it gives that branch. `protected` runs stand outside that: they read `protected` records and what the merge queue built for their commit.
- **A developer machine's base depends on `gh stack`'s file format.** The client reads `schemaVersion` 1 and takes no base from another version, so a new format costs developer machines their base until the client reads it. A stack that another tool keeps gives no base either: its users set `cache.sharing.baseBranch`.
- **A task that only pull requests run is built once per pull request.** No push builds it, so `protected` never holds its result, and a pull request takes none from an unrelated one. The first run of each pull request executes the task, and that pull request's later runs hit. No option shares those results across pull requests: [Alternatives considered](#alternatives-considered) says what that would take.
- **Right after a merge, a new pull request waits for the push's results.** The merged pull request's results sit in a partition that a new pull request doesn't name. A pull request opened on the merged commit hits once the push to the protected branch stored its results, and runs the tasks until then.
- **An endorsed hit costs a small store, and so does a push after a merge queue.** Each task that hits in its base's partition stores its result again, once per pull request and input state: the next run finds the result in its own partition. A push after a merge queue stores each of the queue's results again, with its index entry. Neither uploads an archive, and each adds the run's manifest.
- **A hit from the local store endorses nothing.** A runner that keeps the local store between jobs, a self-hosted one for example, can hold its base's result there. The run then reads no remote record and stores none: the pull request's partition doesn't get the result, and a pull request stacked on it runs the task once. A push that finds its merge queue's results in the local store leaves `protected` without them in the same way, and a pull request cut from that commit runs those tasks.
- **The queue rule assumes that the branch moves to the commit the queue built.** GitHub's documentation doesn't state that the commit a merge group builds is the one its branch gets. When the two differ, the push names a partition that holds nothing and builds again, and the queue's results expire unread. Nothing unsafe happens.
- **The token's `sha` claim is documented by example alone.** It appears in GitHub's example token and not in its table of claims. A server that gets a merge queue's token without it has no partition for the store and rejects it, and the push builds.
- **Small stores are costly on the reference server.** A store reserves about 10 MiB whatever its size ([vite-plus-remote-cache-cloudflare#48](https://github.com/voidzero-dev/vite-plus-remote-cache-cloudflare/issues/48)), an isolate admits two at a time, and a run waits for its uploads before it exits. Small stores stay rare: an index entry when a task's path set is new to its branch and to the default branch, when a hit in a stack copies it from the base, or when a lookup wouldn't reach the selector, a second store when the entry can't carry the selector, a result stored again after a hit in a stack or from a merge queue, and one manifest per run.
- **A task that alternates between many path sets stores more.** With full lists, the run's own lineage gets 4 of a lookup's 8 turns, or 3 when the run has a base. A task that cycles through more path sets than that stores an index entry each time it returns to one past its turns.
- **Parallel jobs store duplicates.** Jobs of one push that run the same task read the same lists before any of them stores, and each adds its entry. With k such jobs, a selector takes k of a key's N slots, and the list reaches back N/k path sets. The jobs also store k results under one key, and a fetch returns every one.
- **Env states share a key's N entries.** Results of one file state that differ in an env a tool asked for sit under one key. Past N such states in a partition the oldest goes, and duplicates from parallel jobs take entries too. A build matrix over such an env with more than N values loses results. Naming the env in the task's `env` config moves it into the weak fingerprint, where each value has its own key. Today every input state of a task shares one key's 8 entries.
- **A cold machine can't name a changed file that an input glob matched.** A remote result leaves out the list of those files, so a miss there says that they changed. Today it names the first one. A machine that ran the task before keeps the list and names the file.
- **Expiry can cause a miss.** The server doesn't extend retention on reads. An index entry can expire before the results it leads to, so the client stores a fresh index entry when the newest one is older than half the retention. The list holds both until the older one expires. A selector travels in its index entry or is stored with every entry that names it, so it lasts as long as the entry. One that the remote cache lost anyway counts as out of reach, and the next run that ends with it stores it again. Results expire as they do today: a task whose inputs never change runs once per retention period.
- **A stacked pull request hits less after the default branch moves.** A `pull_request` run builds the merge of its head and its base. The run of pull request A includes the default branch's newest commits, and B, stacked on A, builds on A's head without them. For a task whose inputs both A and those commits changed, A's result doesn't match what B sees, and B runs the task until A merges those commits in.
- **A scheduled or manual run on the default branch doesn't reuse its own results.** Its results count as `shared:<branch>` in the local store, and it accepts `protected` results alone. On a runner that keeps the local store between runs, a task that only such runs execute, a nightly end-to-end suite for example, runs every time, where today it hits its previous result. A task that pushes also run hits the `protected` result the last push built.
- **A cold miss can start without its reason.** The inline line then shows the miss alone, and the reason appears in the full summary. The run waits up to 300 ms for such reasons once its tasks are done, and a reason that takes longer is lost. A reason that compares a fetched result reads the task's inputs while the task runs, so a file the task rewrites can change it.
- **A cold run fetches manifests it may not need.** The fetches start with the first lookup that has no run to compare with, so a run whose tasks all hit makes one fetch per lineage that it doesn't use.
- **A run that stored no result leaves no manifest.** A branch can reach its newest state by hits alone: a revert to a state that an earlier run built, or a first run that restores everything from the default branch. A later miss on a cold machine is then explained against an older run of the branch, or a run of its base or of the default branch, and its reason can name changes that came before the branch's last run.
- **Manifests share N slots per lineage.** A fetch returns up to N manifests, and the client uses one. A workflow with more than N jobs on one OS can push out the last push's manifests before the next push reads them. A cancelled run stores none, and neither does a run whose manifest exceeds the server's value limit, 4 MiB on the reference server. Each case loses the reason for a miss. None loses a hit.
- **The fingerprint misses the toolchain.** A program outside the workspace enters the weak fingerprint by name, and reads outside the workspace aren't tracked. A pull request that changes the Node.js version in its workflow produces results under the same fingerprints. `protected` runs don't read them. The pull requests stacked on it do.
- **A hit removes only what the runner saw the task write.** Files stay that a tool left when it ran outside `vp run`, and files that were there before `vp cache clean --all` removed the records. With inferred outputs, a file the task looked at before it wrote it, even to find it missing, counts as read, so it stays out of the record until a hit restores it: a tool that checks its outputs before writing them still leaves another state's files behind. A tool that doesn't empty its output folder leaves them when it runs, and output globs archive them with the new result, as today. A result has a related bound. A tool that skips outputs without a state file, by comparing modification times for example, gives the runner no sign, and the archive of its run lacks an output that the runner never saw its configuration write, as it does today.
- **Another configuration's files in a shared folder can cost a run.** A result carries what its own run did to them, and a result from an empty tree carries nothing. With a tool that empties its output folder, the first hit of a CI result after a switch of modes runs the task, and that run's result serves the next switch. With a tool that leaves the other mode's files, they are there on every later lookup, so each new result from an empty tree runs once in such a tree. A folder per mode, or a task per mode, avoids both. One file of another configuration that a run leaves in a folder makes the run spare the whole folder, so its hits keep there what the run removed. Arguments after the task's name belong to the task's identity, so two runs that differ in them aren't configurations of one task, and a hit of one never removes the other's files.
- **A tree whose outputs the store doesn't know keeps an incremental task's results local.** After a build outside `vp run`, `vp cache clean --all`, or an upgrade that changes the worktree records or the encoding of a task's configuration, each result of such a task is bound to its state files: unchanged inputs hit, and a switch back to an earlier state runs the task, as today. The run's summary names the state files. This lasts until they are deleted, a whole result is hit, or the task names its outputs with globs that cover the tool's output folder. The same holds for a task that reads a generated file before it overwrites it in place.
- **State files are told by what a run did, with blind spots.** A tool that deletes its state file and writes it again looks as if it started from nothing. A file system without creation times leaves a first run's results bound, since nothing shows that the run created its state file. Windows keeps a file's creation time when the file is deleted and created again within 15 seconds, so a tool that checks its outputs, empties its folder and writes them again gets bound results in a tree the store doesn't know, once: the next run sees the file ids change. And a build that writes nothing in a tree the store doesn't know stores a result without files. With inputs that leave the state file out, a worktree without outputs hits it and gets none, as today.
- **After a failed run, results can depend on the files it left.** A compiler that writes its outputs and then reports an error leaves files that its next runs skip. Their results list those files until a successful run writes them again, and a worktree without them runs the task where it could have hit.
- **A target picked by an input's content looks like an incremental build.** One configuration then builds both targets, the run for one leaves the other's files unchanged, and its result holds them. A hit of that result brings the other target back as it was when the result was made. An env or an argument that picks the target gives each target its own configuration.
- **An incremental tool's archives grow to its whole output.** Each result of such a task holds every output in its configuration's record, where today it holds the files that one run wrote. A file the tool never removes, the output of a deleted source for example, stays in the archives as it stays on disk.
- **A hit reads its archive twice.** It lists the archive's files before it unpacks them. Listing a 143 MB archive of 5,000 files took 0.07 s with the system `tar`, and unpacking it 1.4 s.
- **Outputs that embed absolute paths cross worktrees.** Today a local hit restores what the same checkout wrote. A result from another worktree carries that worktree's paths, as a remote hit from CI does today.
- **One database serves every worktree of a repository.** SQLite can't use WAL mode on a network file system. A user whose home directory sits on one moves the store with `XDG_CACHE_HOME` or `VITE_CACHE_PATH`. A damaged database costs the whole store: the run deletes it and starts empty.
- **A run that can't write the user's cache directory loses its local cache.** A sandbox that keeps the home directory read-only is the common case. Each run there executes its tasks unless the remote cache has them. Letting the sandbox write `<cache>/projects` restores the local cache.
- **The local store has no size limit.** Age alone bounds it: a week of runs across every worktree, and each worktree's last state until that worktree goes idle. `vp cache clean` removes the results sooner.

### Measured request cost

The client on `main` (e0c872c1) and this RFC's client ran the same sequence of runs through a proxy that counted each request, over HTTP/1.1 on loopback. Today's client ran against the reference server, and this RFC's client against the same server behind a test layer that keeps each partition's records apart. The workspace has 4 packages and 8 tasks. Four tasks name their inputs and write a 48 KB output. Four have inferred inputs and read 101 files each, and an index entry carries each one's selector. A row is one `vp run` of all 8 tasks, and a new runner starts with an empty local store. Each cell reads today → this RFC.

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

The next table splits this RFC's requests by what they are for. Its last two runs are of a pull request stacked on the first one, which today's client didn't make.

| Run                                                       | Lookup fetches | Miss reason fetches | Downloads | Result stores | Endorsement stores | Index stores | Manifest stores | Requests |
| --------------------------------------------------------- | -------------- | ------------------- | --------- | ------------- | ------------------ | ------------ | --------------- | -------- |
| Default branch: first push, empty remote cache            | 8              | 1                   | 0         | 8             | 0                  | 4            | 1               | 22       |
| Default branch: re-run, no change, new runner             | 12             | 1                   | 4         | 0             | 0                  | 0            | 0               | 17       |
| Default branch: pushes 2 to 5, each                       | 12             | 2                   | 3         | 2             | 0                  | 0            | 1               | 20       |
| Pull request: first run and second push, each             | 16             | 3                   | 3         | 2             | 0                  | 0            | 1               | 25       |
| Pull request: re-run, no change, new runner               | 16             | 2                   | 4         | 0             | 0                  | 0            | 0               | 22       |
| Developer machine: default branch, empty store            | 12             | 1                   | 4         | 0             | 0                  | 0            | 0               | 17       |
| Developer machine: one file changed locally               | 3              | 0                   | 0         | 0             | 0                  | 0            | 0               | 3        |
| Stacked pull request: first run, no change since its base | 20             | 3                   | 4         | 0             | 2                  | 0            | 1               | 30       |
| Stacked pull request: re-run, new runner                  | 20             | 3                   | 4         | 0             | 0                  | 0            | 0               | 27       |
| All 14 runs                                               | 171            | 25                  | 38        | 20            | 2                  | 4            | 8               | 268      |

A lookup fetch reads an index entry or a result to decide between hit and miss. A miss reason fetch reads the [run manifests](#the-run-manifest) of a lineage, or the result of an earlier run that a missed task compares with. A download is an output archive.

After a local miss, today's client sends one fetch per task. This RFC's client sends, for a task whose index names one selector:

| Task                  | Lookup fetches |
| --------------------- | -------------- |
| Inputs named by globs | 1              |
| Inferred inputs       | L + 1          |

L is the number of lineages the run reads: 1 on the default branch, 2 on a branch cut from it, 3 for a stacked pull request. An index that names no selector ends the lookup, so the four tasks with inferred inputs sent L fetches each on the first push. A selector with its own record adds one fetch on a machine that doesn't hold it. A run on a machine with no earlier run of its tasks adds L manifest fetches, whether its lookups hit or miss, and one result fetch for each miss that the pre-run fingerprint doesn't explain.

- **Bodies shrink.** A fetch request carries a 32-byte key and the partitions it accepts in 57 to 87 bytes, against a whole key in 1,117. A fetch response averages 842 bytes, against 2,192: today a key collects every input state of its task and a fetch returns them all, so the default branch's fetch responses grew from 11.0 KB at push 2 to 19.2 KB at push 5. Here a result's key holds one state. The manifest fetch grows in its place, up to the N manifests that a lineage keeps: 1.5 KB after one run and 7.3 KB after five.
- **Miss reasons take 25 of the 196 fetches.** 19 read manifests and 6 read the result of an earlier run. No task waits for them: they add requests to the server's bill, and to a run at most the 300 ms it waits at its end for late reasons. A run whose lookups all hit still sends its L manifest fetches: they go out with the first lookup, before the client knows of a miss.
- **Endorsement cost the stacked pull request two stores, once.** Its first run restored two results from its base's partition and stored each in its own: 431 bytes for the one with an output, which names the blob the server holds and uploads nothing, and 1,847 bytes for the one without. A manifest followed. Its other six hits came from `protected`, which a run doesn't endorse, and its re-run stored nothing.
- **Request headers grow, and HTTP/2 isn't in it.** Over HTTP/1.1 a fetch request carries 155 header bytes against 128, and a store 1,293, most of it the upload token. The test layer answers with about 155 header bytes where the reference server sends 300, so the header column understates a production server by about 25 KB over the 12 runs. Over HTTPS the fetches of this RFC share an HTTP/2 connection, which compresses repeated headers. Nobody has measured that.
- **A cold hit of a task with inferred inputs takes two round trips in a row,** index and result, where today it takes one, and three when the selector has its own record. The requests of one round trip go out together. A run's first fetch goes alone, so its first lookup takes one more: the first index fetch, then the other index fetches with the manifests, then the result.
- **The mix decides the ratio.** Half of the sample's tasks have inferred inputs. A workspace with more of them, with more pull request runs, or with deeper stacks sends more requests per task than this one.

## Alternatives considered

- **More entries per key.** It keeps one request per lookup. Slots still hold input states, so reach stays at N states for the whole repository.
- **Per-pull-request scopes on the server** ([vite-plus-remote-cache-cloudflare#16](https://github.com/voidzero-dev/vite-plus-remote-cache-cloudflare/issues/16)). The server would keep a scope per pull request, merge scopes on fetch, and expire them. This RFC takes the part that needs the server: a partition per writer, named from its token, which a pull request's job can't choose. The client names the partitions a fetch reads, so the server merges nothing and knows no pull request. Lineage stays in the client. Its lists are hints that nothing needs to enforce, and the local cache uses the same lists.
- **Trust class hashed into the key by the client.** The server would need no change. A pull request's job holds a valid token, so it could store under a `protected` key by setting two environment variables, and the default branch would restore the result.
- **Two namespaces, one per class.** Today's write policy would enforce the split: pull request uploads off in one namespace, on in the other. Each repository would configure two endpoints, a wrong pairing would go unnoticed, and each further level of trust would need another namespace.
- **Signed results.** Runs on a protected branch would sign with a key that pull request jobs can't read, and readers would verify with a public key in the config. It works with any server. Each repository would manage a key pair, and stores from pull requests could still push out the default branch's entries. It can come later for servers that can't tell writers apart.
- **Index entries that carry every selector.** An entry carries a selector of up to 2 KiB, which saves a cold machine a round trip and up to N requests per task. Past that bound the bytes outweigh the requests: a machine downloads the lists on each remote lookup, with the selectors it already holds, and a selector that several lineages list is stored once in each. Eight entries of the 13.4 KB `tsc --noEmit` selector in each of three lists would move 320 KB for one task. Measurements of selector sizes in real workspaces can move the bound.
- **Envs that tools ask for, in the selector.** Each env state would have its own key, with no limit of N. A task that names its inputs would then get a selector whenever its tool asks for an env, as `vite build` does, and the client would find that selector through the index. A client built that way sent 4 fetches for a cold hit of such a task on the default branch and 5 on a pull request, against one today, and stored a selector and an index entry for it.
- **Input glob hashes in the index key.** The weak fingerprint would then be the pre-run fingerprint, as in BuildXL. Nothing would change for a task that names its inputs, which reads no index. A task that also keeps inference on would pay what [Fingerprints](#fingerprints) lists: an index entry for each input state, and a shorter reach across branches.
- **The matched files in the remote result.** A cold miss would name the changed file, as today, and each result would carry about 19 bytes for every file its globs match.
- **Observations out of the remote result too.** They serve miss explanations alone, as the list of matched files does, and they too grow with every path. A task that names its inputs says where to look when its files change: its globs. A task with inferred inputs has no such list, so the name of the changed file is the one pointer a developer gets.
- **Lineage from commit ancestry.** It matches "the work a run builds on" better than branch names do. CI checkouts are shallow by default, so the client can't walk history there.
- **No trust class.** The default branch would reuse a merged pull request's results. It would also restore outputs from unreviewed code and from toolchains the fingerprint can't see.
- **An option that lets `protected` runs accept `shared` results.** A default-branch run after a merge would reuse the pull request's results when the merged files equal the ones the pull request built. A task whose selector changed in the pull request would still run: the new selector sits in the pull request's lineage, which the default branch doesn't read. The option would add a name for every `shared` partition to the protocol and a listing of those partitions to every server, and it would restore outputs from toolchains the fingerprint can't see. A merge queue gives the reuse with results built from the commit that lands.
- **Repository-wide `shared` results, as the default or as an option.** Every pull request and developer machine would accept every `shared` result, and a stack of any depth would hit without endorsing. Every pull request's job could then put files into every other pull request's worktree and into developers' checkouts, and the fingerprint doesn't cover what a job stores. Accepting the results doesn't find them either: a lookup reaches a result through a selector that one of the run's own lineages lists. A task with inferred inputs that only pull requests run would still build once per pull request, unless every pull request also read and wrote one repository-wide index.
- **Finding a stack's chain in place of endorsing.** A run would name the partition of every branch below it. A CI job knows its base and nothing below: on every run it would ask GitHub for the pull request of each base, with a token that can read pull requests. Endorsing keeps each run to the one base its environment names, for a small store per hit.
- **Merge queue runs writing `protected`.** The push after the merge would hit with no second store. A merge group's commit isn't on the branch when the queue builds it, and a group that fails never gets there, so `protected` would hold results of code that no protected branch has. Kept by commit, a queue's result reaches `protected` through the push that arrives at that commit.
- **The store inside the repository.** Under the common git directory, the store would live and die with the repository, and none of the build tools we surveyed keeps its cache there. Under the main worktree's `node_modules/.vite`, as [Turborepo](https://turborepo.dev/docs/crafting-your-repository/caching) does with `.turbo/cache`, a bare repository has no place for it. [Nx](https://nx.dev/docs/kb/change-cache-location) keeps one directory per workspace under the user's home, and this RFC does the same.
- **A fallback to the workspace when the cache directory can't be written.** Nx falls back to the checkout's own folder. A sandboxed run would keep its local cache, and the client would keep two locations and the rules to pick between them. `vp`'s other caches skip a failed write, and the task cache does the same.
- **A lineage that carries a merged pull request's selectors to the default branch.** Pull requests could write a second index entry to a lineage their target reads, or every run could index by the hash of its git tree. Either adds an index request to every task of every run, to save one run of the tasks whose selector changed, and only if `protected` runs accepted `shared` results. A merge queue gives the same hit without it.
- **Wider file hashes.** 128 bits would add 8 bytes per observed path to every result, and a cryptographic hash would also slow each lookup. Nx and Turborepo key whole tasks by 64-bit hashes.
- **A batch fetch endpoint.** It would cut the request count on the server's bill. It would add partial failures and a framed response for every server to implement. It can come later as an optional endpoint: a client falls back to single fetches on `404`.
- **Stores from pushes to any branch.** A workflow that runs on `push` would write as a pull request does. The server's write policy would need a third rule, and a pull request's run covers the same commits.
