# Cancellation

`vp run` handles two kinds of cancellation: **Ctrl-C** (user interrupt) and **fast-fail** (a task exits with non-zero status). Both prevent new tasks from being scheduled, prevent caching of in-flight results, and stop [remote cache lookups](#remote-cache-lookups), but they differ in how they treat running processes and [remote cache uploads](#remote-cache-uploads).

## Ctrl-C

When the user presses Ctrl-C:

1. The OS delivers SIGINT (Unix) or CTRL_C_EVENT (Windows) directly to all processes in the terminal's foreground process group — both the runner and child tasks. This is standard OS behavior, not something `vp run` implements.
2. No new tasks are scheduled after the signal.
3. Results of in-flight tasks are **not cached**, even if a task handles the signal gracefully and exits 0. The output may be incomplete, so caching it would risk false cache hits on subsequent runs.

## Fast-fail

When any task exits with non-zero status:

1. All other running child processes are killed immediately (`SIGKILL` on Unix, `TerminateJobObject` on Windows).
2. No new tasks are scheduled.
3. Results of other in-flight tasks are **not cached** (they were killed mid-execution).

With `--no-bail`, as in pnpm, a failed task doesn't cancel the run. Running tasks aren't killed, new tasks keep being scheduled, and tasks that succeed are cached as usual. Tasks that depend on a failed task, directly or through other tasks, don't run. Like tasks that fast-fail never started, they aren't shown in the summary. A task whose script runs `vp run` fails if any task in that run fails, and in a `&&`-chained command, the commands after a failed one don't run. Once every task that can run has finished, `vp run` exits with a non-zero status: the failed task's exit code if one task failed, or 1 if more did. Ctrl-C still cancels the run.

Without `--no-bail` or `--bail`, the `VP_RUN_BAIL` environment variable decides: `VP_RUN_BAIL=false` works like `--no-bail`, for example in CI. It accepts only `true` and `false`. Without the variable either, `bail: false` in the `run` block of the workspace root's `vite.config.*` turns fast-fail off for every `vp run` in the workspace. `--bail` turns fast-fail back on, overriding `VP_RUN_BAIL=false`, `bail: false` or an earlier `--no-bail`; of the two flags, the last one passed wins. `--continue` isn't accepted: `vp run` reports an error that points to `--no-bail`.

`--no-bail` carries over to every `vp run` in the scripts of the tasks it runs, including one that a task starts as a separate process if that task isn't cached: cached tasks don't get `VP_*` environment variables, so such a `vp run` decides for itself, from `bail` in the config or the default. A `vp run --no-bail` in a task's script applies to the tasks that it runs: when one of them fails, the others keep going, and once they're done, the task with that script fails like any other. If the outer `vp run` bails, it then fast-fails, and a failure elsewhere in the outer run kills the tasks still running in the nested one. The reverse works too: inside a run that doesn't bail, a `vp run --bail` in a task's script fast-fails its own tasks, and the outer run treats its failure like any other task's and keeps going.

## Remote cache lookups

`vp run` fetches the remote cache entries of tasks that aren't ready yet, starting when the first task uses the cache. Each task still checks its entry against its files once it's ready, and only then downloads the outputs. It starts with one fetch and sends more at once, up to 16, as tasks use the entries, so a run that ends early has sent few fetches for nothing. The first fetch that fails, or an entry whose task was ready only more than 10 seconds later, ends this, and the remaining tasks fetch their own entries. An entry that old is fetched again, since another machine may have stored a newer one.

If a download gets no data and the server sends nothing else for 20 seconds either, not even an answer to another fetch, the server counts as unavailable: its downloads stop, and tasks skip the remote cache. `vp run` keeps asking the server in the background, and tasks use it again as soon as it answers. A download that is only slow isn't given up.

Both kinds of cancellation stop remote cache lookups and downloads right away instead of waiting for them to finish or time out. A task whose cache lookup was still in progress doesn't start and doesn't restore cached outputs, even if the lookup found them. Like a task that was never scheduled, it isn't shown in the summary.

## Remote cache uploads

In `read-write` mode, a task's upload to the remote cache starts once its result is cached locally and keeps running after the task finishes, so tasks that depend on it don't wait for it. Once all tasks are done, `vp run` waits for the uploads still running before it prints the summary, with a message saying how many there are.

- Ctrl-C cancels them. Pressed while `vp run` waits, it cancels the uploads right away. Pressed while tasks are running, it cancels the uploads still running once the tasks stop, without the message. Either way, the tasks keep their local cache entries, and the summary warns that they weren't uploaded because they were interrupted.
- Fast-fail doesn't cancel them. A task that succeeded before another task failed is still uploaded.

## Why interrupted tasks are not cached

A task that receives Ctrl-C might exit 0 after partial work (e.g., a build tool that flushes what it has so far). Caching this result would mean the next `vp run` replays incomplete output and skips the real execution. By never caching interrupted results, `vp run` guarantees that the next run starts fresh.
