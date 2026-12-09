# multiple_tasks__label_colors

With color on, each task's label gets its own color, assigned in plan order, in both the command line and the task's output. With color off, the labels carry no escapes, as before.

## `FORCE_COLOR=1 vt run --log=labeled -r check-tty`

color on: the two tasks' labels differ in color

```
\x1b[36m[other#check-tty] \x1b[34m~/packages/other$ vtt check-tty
\x1b[36m[other#check-tty] stdin:not-tty
\x1b[36m[other#check-tty] stdout:not-tty
\x1b[36m[other#check-tty] stderr:not-tty

\x1b[35m[labeled-stdio-test#check-tty] \x1b[34m$ vtt check-tty \x1b[30m\xe2\x8a\x98 \x1b[90mcache disabled
\x1b[35m[labeled-stdio-test#check-tty] stdin:not-tty
\x1b[35m[labeled-stdio-test#check-tty] stdout:not-tty
\x1b[35m[labeled-stdio-test#check-tty] stderr:not-tty

\x1b[90m---
\x1b[34;1mvt run: 0/1 cache hit (0%), 2/2 successful. \x1b[90m(Run \x1b[34m`vt run --last-details`\x1b[90m for full details)
```

## `NO_COLOR=1 vt run --log=labeled -r check-tty`

color off: no escapes in the labels. `other#check-tty` replays from the cache the previous step filled, so replayed output has plain labels too

```
[other#check-tty] ~/packages/other$ vtt check-tty \xe2\x97\x89 cache hit, replaying
[other#check-tty] stdin:not-tty
[other#check-tty] stdout:not-tty
[other#check-tty] stderr:not-tty

[labeled-stdio-test#check-tty] $ vtt check-tty \xe2\x8a\x98 cache disabled
[labeled-stdio-test#check-tty] stdin:not-tty
[labeled-stdio-test#check-tty] stdout:not-tty
[labeled-stdio-test#check-tty] stderr:not-tty

---
vt run: 1/1 cache hit (100%), 2/2 successful. (Run `vt run --last-details` for full details)
```
