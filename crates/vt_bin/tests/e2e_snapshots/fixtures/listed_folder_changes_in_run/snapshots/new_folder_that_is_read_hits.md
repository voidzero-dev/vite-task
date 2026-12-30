# new_folder_that_is_read_hits

test reads `dist/index.js` after it listed the package folder without `dist`. `dist` counts as an input, so it stays in the listing.

## `vtt fs wait-tick . ../../.tick`

Changes from now on have a later time than the folder's last one.

```
```

## `vt run test-and-build`

```
~/packages/app$ vtt fs barrier ../../.barrier listed 2 mkdir dist write dist/index.js built barrier ../../.barrier built 2 ⊘ cache disabled
~/packages/app$ vtt fs list . barrier ../../.barrier listed 2 barrier ../../.barrier built 2 read dist/index.js


~/packages/app$ vtt print done ⊘ cache disabled
done

---
vt run: 0/1 cache hit (0%), 3/3 successful. (Run `vt run --last-details` for full details)
```

## `vt run test`

```
~/packages/app$ vtt fs list . barrier ../../.barrier listed 2 barrier ../../.barrier built 2 read dist/index.js ◉ cache hit, replaying

---
vt run: cache hit.
```
