# folder_of_the_last_run_is_listed_before_the_next

lint-src lists `src`. Before its first run, `vp run` doesn't know that it will, so it can't tell that `src/dist` is new. Before the second run, it does.

## `vtt fs wait-tick src ../../.tick`

```
```

## `vt run lint-and-build-src`

```
~/packages/app$ vtt fs barrier ../../.barrier listed 2 mkdir src/dist write src/dist/index.js built barrier ../../.barrier built 2 ⊘ cache disabled
~/packages/app$ vtt fs list src barrier ../../.barrier listed 2 barrier ../../.barrier built 2


~/packages/app$ vtt print done ⊘ cache disabled
done

---
vt run: 0/1 cache hit (0%), 3/3 successful. (Run `vt run --last-details` for full details)
```

## `vtt rm -r src/dist ../../.barrier`

as on a clean checkout

```
```

## `vtt fs wait-tick src ../../.tick`

```
```

## `vt run lint-and-build-src`

```
~/packages/app$ vtt fs barrier ../../.barrier listed 2 mkdir src/dist write src/dist/index.js built barrier ../../.barrier built 2 ⊘ cache disabled
~/packages/app$ vtt fs list src barrier ../../.barrier listed 2 barrier ../../.barrier built 2 ○ cache miss: 'dist' removed from 'packages/app/src', executing


~/packages/app$ vtt print done ⊘ cache disabled
done

---
vt run: 0/1 cache hit (0%), 3/3 successful. (Run `vt run --last-details` for full details)
```

## `vtt rm -r src/dist`

as on a clean checkout

```
```

## `vt run lint-src`

```
~/packages/app$ vtt fs list src barrier ../../.barrier listed 2 barrier ../../.barrier built 2 ◉ cache hit, replaying

---
vt run: cache hit.
```
