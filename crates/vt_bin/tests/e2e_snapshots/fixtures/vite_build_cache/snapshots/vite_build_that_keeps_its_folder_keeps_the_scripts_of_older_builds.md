# vite_build_that_keeps_its_folder_keeps_the_scripts_of_older_builds

With `emptyOutDir: false` Vite leaves what is in the output folder. The file name of the script follows `label.txt`, an input, like a name that carries a content hash: each build adds a script next to the older ones. A hit does the same. The first build met no other script, so its result tells nothing about one: the task builds once more next to `main-b.js`, and from then on a hit of either build keeps the other's script.

## `vtt write-file label.txt a`

the config names the script `main-a.js`

```
```

## `vt run build-keep`

writes `dist-keep/assets/main-a.js`

```
$ vite build --config vite.keep.config.js
```

## `vtt write-file label.txt b`

the config names the script `main-b.js`

```
```

## `vt run build-keep`

writes `assets/main-b.js` and leaves `assets/main-a.js`

```
$ vite build --config vite.keep.config.js ○ cache miss: 'label.txt' modified, executing
```

## `vtt write-file label.txt a`

the config names the script `main-a.js`

```
```

## `vt run build-keep`

the first result tells nothing about `assets/main-b.js`: the task runs, and Vite leaves the file

```
$ vite build --config vite.keep.config.js ○ cache miss: 'dist-keep/assets' holds another run's outputs, executing
```

## `vtt list-dir dist-keep/assets`

both scripts are there

```
main-a.js
main-b.js
```

## `vtt write-file label.txt b`

the config names the script `main-b.js`

```
```

## `vt run build-keep`

a hit of the second build

```
$ vite build --config vite.keep.config.js ◉ cache hit, replaying

---
vt run: cache hit.
```

## `vtt write-file label.txt a`

the config names the script `main-a.js`

```
```

## `vt run build-keep`

a hit of the last build

```
$ vite build --config vite.keep.config.js ◉ cache hit, replaying

---
vt run: cache hit.
```

## `vtt list-dir dist-keep/assets`

both scripts are there

```
main-a.js
main-b.js
```

## `node dist-keep/assets/main-a.js`

```
a
```
