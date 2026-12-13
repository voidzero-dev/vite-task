# dry_run_counts_a_hit_that_removes_outputs_as_a_write

`after-optional` reads `maps/**`, which `optional` writes or removes. A hit of the result of `optional` without the source map restores no file and removes `maps/debug.map`. In the JSON of a dry run, the step that waits on such a hit is `unknown`, as after a hit that restores a file.

## `vt run after-optional`

`emit.txt` is empty: `optional` writes nothing

```
$ vtt fs rm maps copy-listed emit.txt maps

$ vtt print checked
checked

---
vt run: 0/2 cache hit (0%), 2/2 successful. (Run `vt run --last-details` for full details)
```

## `vtt write-file emit.txt sources/debug.map`

the config asks for the source map

```
```

## `vt run after-optional`

`optional` writes `maps/debug.map`

```
$ vtt fs rm maps copy-listed emit.txt maps ○ cache miss: 'emit.txt' modified, executing

$ vtt print checked ○ cache miss: 'debug.map' added in 'maps', executing
checked

---
vt run: 0/2 cache hit (0%), 2/2 successful. (Run `vt run --last-details` for full details)
```

## `vtt write-file emit.txt `

the config asks for no source map

```
```

## `vtt pipe-stdout -- vt run --dry-run --json after-optional`

the first result of `optional` tells nothing about `maps/debug.map`, so `optional` would run, and the step after it is unknown

```
--- stdout ---
{"$schema":"<schema>","version":1,"workspaceRoot":"<workspace>","plan":{"after-optional":{"package":".","name":"after-optional","dependsOn":["optional"],"steps":[{"program":"<vtt>","args":["print","checked"],"cache":{"status":"unknown","baseline":{"durationMs":<ms>}}}]},"optional":{"package":".","name":"optional","steps":[{"program":"<vtt>","args":["fs","rm","maps","copy-listed","emit.txt","maps"],"cache":{"status":"changed","baseline":{"durationMs":<ms>},"changes":[{"kind":"outputFolder","folder":"maps"}]}}]}}}
```

## `vt run after-optional`

`optional` runs and removes `maps`

```
$ vtt fs rm maps copy-listed emit.txt maps ○ cache miss: 'maps' holds another run's outputs, executing

$ vtt print checked ◉ cache hit, replaying
checked

---
vt run: 1/2 cache hit (50%), 2/2 successful. (Run `vt run --last-details` for full details)
```

## `vtt write-file emit.txt sources/debug.map`

the config asks for the source map

```
```

## `vt run after-optional`

a hit restores `maps/debug.map`

```
$ vtt fs rm maps copy-listed emit.txt maps ◉ cache hit, replaying

$ vtt print checked ◉ cache hit, replaying
checked

---
vt run: 2/2 cache hit (100%), 2/2 successful. (Run `vt run --last-details` for full details)
```

## `vtt write-file emit.txt `

the config asks for no source map

```
```

## `vtt pipe-stdout -- vt run --dry-run --json after-optional`

`optional` is a hit that removes `maps/debug.map`, so the step after it is unknown

```
--- stdout ---
{"$schema":"<schema>","version":1,"workspaceRoot":"<workspace>","plan":{"after-optional":{"package":".","name":"after-optional","dependsOn":["optional"],"steps":[{"program":"<vtt>","args":["print","checked"],"cache":{"status":"unknown","baseline":{"durationMs":<ms>}}}]},"optional":{"package":".","name":"optional","steps":[{"program":"<vtt>","args":["fs","rm","maps","copy-listed","emit.txt","maps"],"cache":{"status":"hit","baseline":{"durationMs":<ms>}}}]}}}
```

## `vt run after-optional`

the hit removes the file, and `after-optional` hits its result without the file

```
$ vtt fs rm maps copy-listed emit.txt maps ◉ cache hit, replaying

$ vtt print checked ◉ cache hit, replaying
checked

---
vt run: 2/2 cache hit (100%), 2/2 successful. (Run `vt run --last-details` for full details)
```

## `vtt stat-file maps/debug.map`

```
maps/debug.map: missing
```
