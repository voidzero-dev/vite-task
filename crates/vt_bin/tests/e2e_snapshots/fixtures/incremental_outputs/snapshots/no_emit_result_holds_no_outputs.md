# no_emit_result_holds_no_outputs

The task's command changes from `tsc` to `tsc --noEmit`. The result of the new command holds no file, though the JavaScript of the old one was there when it ran.

## `vt run switch`

writes `dist/a.js` and `dist/b.js`

```
$ tsc --pretty false
```

## `vtt replace-file-content vite-task.json 'tsc --pretty false' 'tsc --noEmit'`

the command no longer emits

```
```

## `vt run switch`

writes nothing

```
$ tsc --noEmit ○ cache miss: args changed, executing
```

## `vtt rm dist/a.js`

```
```

## `vtt rm dist/b.js`

```
```

## `vt run switch`

a hit

```
$ tsc --noEmit ◉ cache hit, replaying

---
vt run: cache hit.
```

## `vtt list-dir dist`

no JavaScript came back

```
```
