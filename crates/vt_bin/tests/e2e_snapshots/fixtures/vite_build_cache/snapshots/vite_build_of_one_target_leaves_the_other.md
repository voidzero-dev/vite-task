# vite_build_of_one_target_leaves_the_other

One task builds `dist/client` or `dist/server`, by the env `TARGET`. Each target's result holds that target alone: a hit of the server's result leaves the client as its last build made it.

## `TARGET=client vt run build-target`

```
$ vite build --config vite.targets.config.js
```

## `TARGET=server vt run build-target`

built next to client v1

```
$ vite build --config vite.targets.config.js ○ cache miss: env 'TARGET' changed, executing
```

## `vtt replace-file-content src/client.js 'client v1' 'client v2'`

only the client changes

```
```

## `TARGET=client vt run build-target`

builds client v2

```
$ vite build --config vite.targets.config.js ○ cache miss: env 'TARGET' changed, executing
```

## `TARGET=server vt run build-target`

a hit of the server's result

```
$ vite build --config vite.targets.config.js ◉ cache hit, replaying

---
vt run: cache hit.
```

## `node dist/client/index.js`

the client is still v2

```
client v2
```

## `node dist/server/index.js`

```
server v1
```

## `TARGET=client vt run build-target`

a hit of the client's result

```
$ vite build --config vite.targets.config.js ◉ cache hit, replaying

---
vt run: cache hit.
```

## `vtt list-dir dist`

which keeps the server

```
client
server
```
