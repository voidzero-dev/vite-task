# nested_run_in_sequence

A cached task runs `vt run lint; vt run compile`. Unlike `&&`, `vt` doesn't split `;`, so a shell runs both nested `vt run` calls. The outer run traces the shell, and each inner run traces its own task. The inner runs' spawns must not fail because they already run under the outer run's tracing.

## `vt run check`

inner tasks: cache miss

```
$ vt run lint; vt run compile
$ vtt print-file lint.txt
lint input

$ vtt print-file compile.txt
compile input
```

## `vt run check`

inner tasks: cache hit

```
$ vt run lint; vt run compile
$ vtt print-file lint.txt ◉ cache hit, replaying
lint input

---
vt run: cache hit.
$ vtt print-file compile.txt ◉ cache hit, replaying
compile input

---
vt run: cache hit.
```

## `vtt write-file compile.txt 'changed compile input'`

modify compile's input

```
```

## `vt run check`

lint: cache hit; compile: cache miss, prints the new content

```
$ vt run lint; vt run compile ○ cache miss: 'compile.txt' modified, executing
$ vtt print-file lint.txt ◉ cache hit, replaying
lint input

---
vt run: cache hit.
$ vtt print-file compile.txt ○ cache miss: 'compile.txt' modified, executing
changed compile input
```
