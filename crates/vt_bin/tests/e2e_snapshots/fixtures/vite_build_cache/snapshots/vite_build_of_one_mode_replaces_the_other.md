# vite_build_of_one_mode_replaces_the_other

Two modes build into one folder, which Vite empties, under file names that differ. The build of mode `b` removed what mode `a` put there, and its result says so. The first build of mode `a` found no file of `b`, so mode `a` builds once more next to one. From then on a hit of either mode removes what the other left.

## `APP_MODE=a vt run build-mode`

```
$ vite build --config vite.mode.config.js
```

## `APP_MODE=b vt run build-mode`

empties `dist-mode` and writes `assets/main-b.js`

```
$ vite build --config vite.mode.config.js ○ cache miss: env 'APP_MODE' changed, executing
```

## `vtt list-dir dist-mode/assets`

```
main-b.js
```

## `APP_MODE=a vt run build-mode`

the first result of `a` tells nothing about `assets/main-b.js`: the task runs, and Vite removes the file

```
$ vite build --config vite.mode.config.js ○ cache miss: 'dist-mode/assets' holds another run's outputs, executing
```

## `APP_MODE=b vt run build-mode`

a hit of the result of `b`

```
$ vite build --config vite.mode.config.js ◉ cache hit, replaying

---
vt run: cache hit.
```

## `vtt list-dir dist-mode/assets`

without `main-a.js`

```
main-b.js
```

## `APP_MODE=a vt run build-mode`

a hit of the last result of `a`

```
$ vite build --config vite.mode.config.js ◉ cache hit, replaying

---
vt run: cache hit.
```

## `vtt list-dir dist-mode/assets`

without `main-b.js`

```
main-a.js
```

## `node dist-mode/assets/main-a.js`

```
a
```
