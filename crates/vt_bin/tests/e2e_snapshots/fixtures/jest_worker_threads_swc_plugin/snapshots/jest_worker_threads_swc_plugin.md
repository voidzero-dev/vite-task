# jest_worker_threads_swc_plugin

Jest runs the test file on a worker thread, where `next/jest` transforms it with Next.js's SWC and its `@swc/plugin-remove-console` wasm plugin. On Linux, the wasm runtime gives the thread an alternate signal stack and unmaps it, still registered, when Jest ends the thread. Jest's durations vary, so they're redacted, and Jest's `√` mark for a passed test on Windows is shown as `✓`.

## `vt run test`

```
$ jest --no-cache
 PASS  ./remove-console.test.js
  ✓ next/jest applies the SWC plugin (<ms>)

Test Suites: 1 passed, 1 total
Tests:       1 passed, 1 total
Snapshots:   0 total
Time:        <s>
Ran all test suites.
```

## `vt run test`

cache hit

```
$ jest --no-cache ◉ cache hit, replaying
 PASS  ./remove-console.test.js
  ✓ next/jest applies the SWC plugin (<ms>)

Test Suites: 1 passed, 1 total
Tests:       1 passed, 1 total
Snapshots:   0 total
Time:        <s>
Ran all test suites.

---
vt run: cache hit.
```

## `vtt replace-file-content remove-console.test.js 'removed by the SWC plugin' 'also removed by the SWC plugin'`

change the test file

```
```

## `vt run test`

cache miss: the test file changed

```
$ jest --no-cache ○ cache miss: 'remove-console.test.js' modified, executing
 PASS  ./remove-console.test.js
  ✓ next/jest applies the SWC plugin (<ms>)

Test Suites: 1 passed, 1 total
Tests:       1 passed, 1 total
Snapshots:   0 total
Time:        <s>
Ran all test suites.
```
