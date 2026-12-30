# vitest_browser_firefox_runs_with_its_sandbox

Vitest browser mode runs in headless Firefox with its content sandbox on, as an unmodified Firefox runs. On Linux the sandbox installs seccomp filters of its own, which trap syscalls into Firefox's `SIGSYS` handler, and probes for `SECCOMP_FILTER_FLAG_TSYNC` to install them on every thread at once. The tracker reports that flag as unavailable, so Firefox installs its filter on each thread instead. Playwright's bundled Firefox is unavailable on musl, so this case is skipped there. It is also skipped on Windows, where Firefox intermittently hangs until the step times out.

## `vt run --cache test-firefox`

first Firefox run: cache miss

```
$ VITEST_BROWSER_DEBUG=false vitest run --browser=firefox

 RUN  v<version> <workspace>

 ✓  firefox  src/greeting.test.js (1 test) <duration>
JSON report written to <workspace>/dist/result.json
```

## `vt run --cache test-firefox`

unchanged inputs: cache hit

```
$ VITEST_BROWSER_DEBUG=false vitest run --browser=firefox ◉ cache hit, replaying

 RUN  v<version> <workspace>

 ✓  firefox  src/greeting.test.js (1 test) <duration>
JSON report written to <workspace>/dist/result.json

---
vt run: cache hit.
```
