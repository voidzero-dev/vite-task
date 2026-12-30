# clean_checkout_hits_one_task_at_a_time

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

## `vt run --concurrency-limit 1 ci`

```
$ vtt fs mkdir dist write dist/index.js built ◉ cache hit, replaying

$ vtt fs list . ◉ cache hit, replaying

$ vtt print done ⊘ cache disabled
done

---
vt run: 2/2 cache hit (100%), 3/3 successful. (Run `vt run --last-details` for full details)
```
