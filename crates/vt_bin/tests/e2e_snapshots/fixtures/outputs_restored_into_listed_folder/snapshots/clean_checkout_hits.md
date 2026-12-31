# clean_checkout_hits

## `vt run build`

```
$ vtt fs mkdir dist write dist/index.js built
```

## `vt run lint`

```
$ vtt fs list .
```

## `vtt rm -r dist`

as on a clean checkout with the cache kept

```
```

## `vt run ci`

lint is checked again once `dist` is restored

```
$ vtt fs mkdir dist write dist/index.js built ◉ cache hit, replaying

$ vtt fs list . ◉ cache hit, replaying

$ vtt print done ⊘ cache disabled
done

---
vt run: 2/2 cache hit (100%), 3/3 successful. (Run `vt run --last-details` for full details)
```
