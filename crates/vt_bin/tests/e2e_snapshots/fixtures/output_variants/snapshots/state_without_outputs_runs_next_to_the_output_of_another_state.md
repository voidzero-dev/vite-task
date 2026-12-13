# state_without_outputs_runs_next_to_the_output_of_another_state

`optional` removes `maps`, then copies there what `emit.txt` lists. The task names its inputs and outputs, so it runs without file tracking. The first run with an empty list met no output, so its result tells nothing about `maps/debug.map` and holds no file. Next to that file the task runs, and the result of that run tells that the build removed `maps`: from then on a hit removes the file.

## `vt run optional`

`emit.txt` is empty: the build writes nothing

```
$ vtt fs rm maps copy-listed emit.txt maps
```

## `vtt write-file emit.txt sources/debug.map`

the config asks for the source map

```
```

## `vt run optional`

writes `maps/debug.map`

```
$ vtt fs rm maps copy-listed emit.txt maps ○ cache miss: 'emit.txt' modified, executing
```

## `vtt write-file emit.txt `

the config asks for no source map

```
```

## `vt run optional`

the first result tells nothing about `maps/debug.map`: the task runs, and removes `maps`

```
$ vtt fs rm maps copy-listed emit.txt maps ○ cache miss: 'maps' holds another run's outputs, executing
```

## `vtt stat-file maps/debug.map`

```
maps/debug.map: missing
```

## `vtt write-file emit.txt sources/debug.map`

the config asks for the source map

```
```

## `vt run optional`

a hit restores `maps/debug.map`

```
$ vtt fs rm maps copy-listed emit.txt maps ◉ cache hit, replaying

---
vt run: cache hit.
```

## `vtt stat-file maps/debug.map`

```
maps/debug.map: exists
```

## `vtt write-file emit.txt `

the config asks for no source map

```
```

## `vt run optional`

a hit of the last result removes `maps/debug.map`, as its run did

```
$ vtt fs rm maps copy-listed emit.txt maps ◉ cache hit, replaying

---
vt run: cache hit.
```

## `vtt stat-file maps/debug.map`

```
maps/debug.map: missing
```
