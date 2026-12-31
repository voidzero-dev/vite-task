# new_folder_misses

build makes `dist` after lint listed the package folder. lint never saw `dist`, so its result isn't replayed with `dist` there.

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

## `vt run lint`

misses because of `dist`

```
~/packages/app$ vtt fs list . barrier ../../.barrier listed 2 barrier ../../.barrier built 2 ○ cache miss: 'dist' added in 'packages/app', executing
```

## `vt run lint`

saw `dist` this time

```
~/packages/app$ vtt fs list . barrier ../../.barrier listed 2 barrier ../../.barrier built 2 ◉ cache hit, replaying

---
vt run: cache hit.
```
