# clean_checkout_without_the_new_folder_hits

build makes `dist` after lint listed the package folder. On a clean checkout with the cache kept, `dist` isn't there yet, just as when lint listed the folder.

## `vtt fs wait-tick . ../../.tick`

Changes from now on have a later time than the folder's last one.

```
```

## `vt run lint-and-build`

```
~/packages/app$ vtt fs barrier ../../.barrier listed 2 mkdir dist write dist/index.js built barrier ../../.barrier built 2 ⊘ cache disabled
~/packages/app$ vtt fs list . barrier ../../.barrier listed 2 barrier ../../.barrier built 2


~/packages/app$ vtt print done ⊘ cache disabled
done

---
vt run: 0/1 cache hit (0%), 3/3 successful. (Run `vt run --last-details` for full details)
```

## `vtt rm -r dist`

as on a clean checkout

```
```

## `vt run lint`

```
~/packages/app$ vtt fs list . barrier ../../.barrier listed 2 barrier ../../.barrier built 2 ◉ cache hit, replaying

---
vt run: cache hit.
```
