# nested_run_in_script

A cached task runs a script that calls `vt run build`, such as a release script. The outer run traces the script, and the inner run traces `build` itself. The inner run's spawn must not fail because it already runs under the outer run's tracing.

## `vt run release`

inner build: cache miss

```
$ node release.mjs
$ vtt print-file src.txt
first build
```

## `vt run release`

inner build: cache hit

```
$ node release.mjs
$ vtt print-file src.txt ◉ cache hit, replaying
first build

---
vt run: cache hit.
```

## `vtt write-file src.txt 'second build'`

modify the inner build's input

```
```

## `vt run release`

inner build: cache miss, prints the new content

```
$ node release.mjs ○ cache miss: 'src.txt' modified, executing
$ vtt print-file src.txt ○ cache miss: 'src.txt' modified, executing
second build
```
