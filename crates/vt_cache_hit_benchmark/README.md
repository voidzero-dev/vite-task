# Cache hit benchmark

Measures the wall time of `vp run` when every task hits the cache, and whether a change moved it. It has four rows:

|               | 216 tasks             | 1 task             |
| ------------- | --------------------- | ------------------ |
| **automatic** | `vp run -r automatic` | one of these tasks |
| **manual**    | `vp run -r manual`    | one of these tasks |

The `automatic` tasks have tracked inputs. The `manual` tasks name the same files with `input` globs. In the rows with 216 tasks, many tasks have the same inputs, so these show what `vp run` saves by sharing work between tasks. The rows with one task show the cost of a single lookup.

Run it locally with:

```sh
just benchmark-cache-hit
```

It needs about 1 GB in the temporary folder.

## How builds are compared

Results from different machines aren't comparable, as the [fspy benchmark](../fspy_benchmark/README.md#how-regressions-are-caught) explains. So CI builds `vp run` twice, from the pull request and from its base, and one job runs both by turns. On `main`, it compares each push with `main` before it. Each iteration gives one ratio between the two builds. The reported change is the median of these ratios, with its quartiles in brackets. The time next to it is the median of the newer build.

A row takes 4 to 100 iterations, and stops after a minute, or two on Windows, if it has enough. With the same code in both builds, most reported changes in CI stayed within about 2%. The largest was 4%, in a row whose quartiles were 22 points apart, so a change means little if its quartiles are far apart. When a run takes many seconds, the row has few iterations and varies more.

To compare two builds locally, pass the other build's `vt` binary with `just benchmark-cache-hit --base PATH`.

It runs for every push to `main` that changes more than Markdown files, where the job summary has the report, and for pull requests with the `ci: bench_hit` label, which get it as a comment. The benchmark only reports. It fails if `vp run` fails or a task misses the cache, which doesn't block merging either.

## What is timed

The whole process, from its start to its exit, with the files in the operating system's file cache. The process is `vt`, the binary of this repository, so the time that `vp` takes to start and to load `vite.config.ts` isn't included.

Each build first runs every task, to fill a cache of its own. Two builds can therefore differ in cache format. In the timed runs, an environment variable makes a task fail if it runs, so every timed run is known to have only hits. Before the timed runs, the benchmark also changes a file and adds a path that was missing, and checks that the task then misses. A task whose inputs weren't recorded would always hit, and look fast.

## The workspace

The files are generated, so that the benchmark needs no installation and every platform gets the same ones. Their number, kinds and sizes, and how many tasks share them, follow a recording of 216 integration test tasks of [void](https://github.com/voidzero-dev/void) on macOS, from December 2026:

|                                  | void    | generated |
| -------------------------------- | ------- | --------- |
| Files, over all tasks            | 431,016 | 431,784   |
| Missing paths, over all tasks    | 486,822 | 486,648   |
| Folders, over all tasks          | 182,467 | 182,088   |
| Distinct paths                   | 114,560 | 115,738   |
| Bytes hashed without any sharing | 82 GB   | 73 GB     |

A few native binaries of 50 to 150 MB, which most tasks load, are three quarters of the bytes in both.

The workspace differs from void in these ways:

- Every task has the same number of inputs, 5,095. In void it's from 792 to 49,065.
- It has no symlinks, while pnpm reaches many of void's files through them.
- The tasks have no outputs to restore, and print nothing.
- void's tasks have no explicit globs. The `manual` tasks exist only here, and depend on the files but not on the missing paths and folders.
