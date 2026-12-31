# recreated_folder_hits

build removes `dist` and makes it again after lint listed the package folder. lint saw `dist`, so its result is replayed with `dist` there.

## `vtt fs mkdir dist wait-tick . ../../.tick`

```
```

## `vt run lint-and-rebuild`

```
~/packages/app$ vtt fs barrier ../../.barrier listed 2 rm dist mkdir dist write dist/index.js built barrier ../../.barrier built 2 ⊘ cache disabled
~/packages/app$ vtt fs list . barrier ../../.barrier listed 2 barrier ../../.barrier built 2


~/packages/app$ vtt print done ⊘ cache disabled
done

---
vt run: 0/1 cache hit (0%), 3/3 successful. (Run `vt run --last-details` for full details)
```

## `vt run lint`

```
~/packages/app$ vtt fs list . barrier ../../.barrier listed 2 barrier ../../.barrier built 2 ◉ cache hit, replaying

---
vt run: cache hit.
```
