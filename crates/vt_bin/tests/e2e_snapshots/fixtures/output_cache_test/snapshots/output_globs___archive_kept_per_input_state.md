# output_globs___archive_kept_per_input_state

When a cached task re-runs (cache miss because an input changed), it writes a new archive and keeps the previous one: each input state has its own result, and its archive is named by the result's key. After two cache-missing runs of the same task the cache directory contains two `.tar.zst` archives.

## `vt run build`

first run: cache miss, writes archive A

```
$ vtt write-file dist/output.txt built
```

## `vtt list-dir node_modules/.vite/task-cache --ext .tar.zst --recursive`

exactly one archive on disk

```
<result key>.tar.zst
```

## `vtt write-file src/main.ts changed`

modify an input so the next run is a cache miss

```
```

## `vt run build`

second run: cache miss, writes archive B and keeps A

```
$ vtt write-file dist/output.txt built ○ cache miss: 'src/main.ts' modified, executing
```

## `vtt list-dir node_modules/.vite/task-cache --ext .tar.zst --recursive`

two archives, one per input state

```
<result key>.tar.zst
<result key>.tar.zst
```
