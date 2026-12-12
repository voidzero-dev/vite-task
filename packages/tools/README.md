This package provides Node.js dependencies and commands for the test suites.

## Remote cache backend

Run `pnpm install` at the repository root to install `remote-cache-server` into this package's `node_modules/.bin`. The workspace self-dependency makes pnpm link the package's own commands there. The E2E harness already includes that directory in PATH. The command runs TypeScript directly using the Node version in `.node-version`.

```sh
remote-cache-server start
VP_REMOTE_CACHE=read-write remote-cache-server run --github-actions vt run build
remote-cache-server stop
```

An E2E case starts its own backend in its first step and stops it in its last, so the backend keeps its state for the whole case. Each subcommand works in the current directory, the case's directory:

- `remote-cache-server start [--entries-per-key N] [--pull-requests] [--old-server]` starts the backend in the background on free loopback ports and returns once it's ready. The namespace keeps the newest `N` entries of each key in each partition, or the Worker's default of 8. With `--pull-requests` it also takes uploads from pull requests, whatever their base. The pinned Worker implements protocol version 1, so the tap answers fetches and stores as a version 2 server does (see below) and adds `VP-Remote-Cache-Protocol: 2` to each of its answers. With `--old-server`, the tap forwards requests and responses unchanged, and `vp` sees a version 1 server, which takes uploads from pull requests for the registered branch alone. The backend runs in its own session and doesn't use the terminal, so the step can finish and Ctrl-C in later steps doesn't reach it. It writes its endpoint, `http://127.0.0.1:<port>/projects/test`, to `remote-cache/server.json`, and its output to `remote-cache/server.log`.
- `remote-cache-server run [--github-actions] [--fault ROUTE=KIND]... [--always-fail ROUTE=KIND]... [--require-header NAME=VALUE]... [--hold-stores N] [--release-after-fetches N] [--hold-manifests-until PATH] [--summary] COMMAND [ARGS...]` runs the command with `VP_REMOTE_CACHE_URL` set to the endpoint. The fixed base path gives the endpoint a namespace path. With `--github-actions`, the command runs as if in a GitHub Actions job with `id-token: write`: `ACTIONS_ID_TOKEN_REQUEST_URL` points to the backend's stand-in for GitHub's token service, and `ACTIONS_ID_TOKEN_REQUEST_TOKEN` defaults to `main-push`. Optional tap overrides apply only to that run: `--fault` injects one-shot faults in FIFO order per route (`/fetch`, `/store`, `/blob`) with kind `503`, `429`, `drop`, or `truncate` (`/blob` only); `--always-fail` applies a fault to every request on that route; `--require-header` rejects cache requests (`/fetch`, `/blob/*`, `/store`) with `403 Missing required header` unless every required header matches, and records an anomaly (failing `stop`) if any required cache header appears on the `/token` OIDC endpoint; `--hold-stores` / `--release-after-fetches` holds `POST /store` requests before forwarding until `N` are concurrently in flight and enough `POST /fetch` requests have arrived; `--hold-manifests-until` holds the answer to each fetch that finds only entries without a blob, as a run manifest's does, until the file `PATH` exists, so a task that creates the file started before its miss reason arrived, and lets the command's tasks start without their miss reasons, which `run` otherwise makes them wait for, while the run waits for the late ones when it ends; `--summary` prints sorted per-outcome counts (plus `max_concurrent_stores`). The command inherits stdio and handles Ctrl-C, which `run` ignores. `run` exits with the command's exit code.
- `remote-cache-server corrupt-blob NUMBER` overwrites a stored blob, numbered as in the request lines, with other bytes.
- `remote-cache-server expire-entry [--before-download] NUMBER` makes the entry whose blob has that number expire now, as if its retention had passed. Nothing removes it, as before the Worker's scheduled cleanup. With `--before-download`, the entry expires when its blob is next requested instead, before the tap forwards the request, as if its retention passed between a fetch and the download.
- `remote-cache-server stop` stops the backend. It fails if the backend answered a request with a 5xx status or couldn't be reached.

A backend whose case directory disappears stops by itself, as does one that has had no requests for ten minutes, e.g. because its case timed out before the stop step.

The endpoint is a tap in front of the backend. It keeps the records of each partition under a key of their own in the backend: a store gets the partition its token earns under version 2's write policy (`protected` for a push to `main`, `shared:<branch>` for a pull request of the branch, `queue:<commit>` for a run of the merge queue of `main` that builds the commit), and the tap passes it on with the token of a push to `main`, which the backend's own policy accepts. A store whose metadata names a blob and that has no blob part gets a copy of that blob, and a `404` if the backend holds none. A fetch gets the entries of the partitions it names, in the order it names them, with `shared:*` standing for every `shared` partition; without names it gets those of `protected`. Blob downloads pass through unchanged. The tap records a line for each response, in the order of the responses. Each line has the method, the path below the base path, and the status. Successful fetch responses add their kind, and exact matches add their entries, newest first within a partition, by the number of each entry's blob, or `-` for an entry without one, with the partition before an entry outside `protected`. A store that the backend keeps outside `protected` ends with the partition, with a commit cut to seven characters, and one that names a blob ends with `blob` and the blob's number. Blob IDs are random, so blob paths and entries show the blob's number in upload order instead, keeping snapshots deterministic. A copy shows the number of the blob it copies. After the command exits, `run` prints the lines for the requests it caused to stderr, and `stop` prints any that are left:

```text
[remote-cache] POST /fetch 404
[remote-cache] POST /store 200
[remote-cache] POST /fetch 200 exact [1]
[remote-cache] GET /blob/1 200
```

The backend is [Vite+'s Cloudflare remote cache](https://github.com/voidzero-dev/vite-plus-remote-cache-cloudflare), at the commit that `package.json` pins, in workerd through Miniflare, with the compatibility settings, bindings, and limits in its `wrangler.jsonc`, and its namespaces limited to `test`. Like a deployment, its database has every migration applied, and the namespace is registered for the endpoint and the repository `owner/repository`. Responses follow [its protocol](https://github.com/voidzero-dev/vite-plus-remote-cache-cloudflare#protocol): for example, a fetch that matches no entry gets a `404`.

It only accepts a store with a GitHub Actions token for a push to the main branch of the registered repository, whose audience is the endpoint. It answers other stores with `401` and `Invalid credentials` for a missing or invalid token, and `403` and `Write not permitted` for a token that the write policy doesn't allow. The Worker fetches GitHub's key set to verify tokens and gets the stand-in's key instead; any other outbound request fails. The stand-in signs tokens for the workflow run that the request token stands for:

| Request token                | Workflow run                                                            |
| ---------------------------- | ----------------------------------------------------------------------- |
| `main-push`                  | A push to `main` of `owner/repository`                                  |
| `pull-request`               | A pull request of `feature` against `main`                              |
| `stacked-pull-request`       | A pull request of `stacked` against `feature`                           |
| `deeper-pull-request`        | A pull request of `deeper` against `stacked`                            |
| `other-pull-request`         | A pull request of `other` against `main`                                |
| `merge-queue`                | A run of the merge queue of `main`                                      |
| `main-push-after-queue`      | The push that moves `main` to the commit that `merge-queue` builds      |
| `scheduled-main`             | A scheduled run on `main`                                               |
| `pull-request-claiming-push` | A pull request of `claiming` whose variables say it is a push to `main` |

Each run states its commit in `GITHUB_SHA` and in its token's `sha` claim, and a pull request's token names its branches in `head_ref` and `base_ref`. `main-push` and `scheduled-main` build one commit, `merge-queue` and `main-push-after-queue` another, and every pull request one of its own.

The Worker keeps its D1 database and R2 bucket in `remote-cache/state/`. Each `start` empties them first.

Run `pnpm --filter vite-task-tools check` for type checking. Run `cargo test -p vt_bin --test e2e_snapshots -- remote_cache --ignored` for the snapshots that use the backend.

Those snapshots are skipped on musl because workerd's prebuilt binaries require glibc.
