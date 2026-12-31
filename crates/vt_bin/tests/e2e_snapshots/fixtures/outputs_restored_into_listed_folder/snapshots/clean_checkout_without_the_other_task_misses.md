# clean_checkout_without_the_other_task_misses

## `vt run build`

```
$ vtt fs mkdir dist write dist/index.js built
```

## `vt run lint`

```
$ vtt fs list .
```

## `vtt rm -r dist`

```
```

## `vt run lint`

nothing restores `dist`

```
$ vtt fs list . ○ cache miss: 'dist' removed from workspace root, executing
```
