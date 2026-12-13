# hit_keeps_the_folder_that_another_state_of_the_inputs_wrote

The file `target.txt` picks the folder that `pick` writes, and it is an input: both targets are states of one configuration. Each result tells what its run did to the other target's file. The server's first run met no file of the client, so the server builds once more next to `picked/client`. From then on a hit of either keeps the other's folder.

## `vtt write-file target.txt picks/server`

the input names the server

```
```

## `vt run pick`

writes `picked/server/out.txt`

```
$ vtt fs copy-listed target.txt picked
```

## `vtt write-file target.txt picks/client`

the input names the client

```
```

## `vt run pick`

writes `picked/client/out.txt` and leaves `picked/server`

```
$ vtt fs copy-listed target.txt picked ○ cache miss: 'target.txt' modified, executing
```

## `vtt write-file target.txt picks/server`

the input names the server

```
```

## `vt run pick`

the server's first result tells nothing about `picked/client/out.txt`: the task runs, and leaves the file

```
$ vtt fs copy-listed target.txt picked ○ cache miss: 'picked/client' holds another run's outputs, executing
```

## `vtt write-file target.txt picks/client`

the input names the client

```
```

## `vt run pick`

a hit of the client's result

```
$ vtt fs copy-listed target.txt picked ◉ cache hit, replaying

---
vt run: cache hit.
```

## `vtt write-file target.txt picks/server`

the input names the server

```
```

## `vt run pick`

a hit of the server's last result

```
$ vtt fs copy-listed target.txt picked ◉ cache hit, replaying

---
vt run: cache hit.
```

## `vtt list-dir picked --recursive`

both targets are there

```
out.txt
out.txt
```
