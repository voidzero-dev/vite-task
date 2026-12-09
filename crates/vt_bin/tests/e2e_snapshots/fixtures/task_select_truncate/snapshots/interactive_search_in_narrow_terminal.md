# interactive_search_in_narrow_terminal

Interactive: in a 52-column terminal, the 50-column prompt fits on one row until the search text pushes it past the edge. Redraws and the final cleanup should clear every row the prompt wrapped onto.

## `vt run`

**→ expect-milestone:** `task-select::0`

```
Select a task (↑/↓, Enter to run, type to search):

  › build    echo build app
    lint     echo lint app
    long-cmd echo aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa…
    test     echo test app
```

**← write:** `b`

**→ expect-milestone:** `task-select:b:0`

```
Select a task (↑/↓, Enter to run, type to search): b

  › build echo build app
```

**← write:** `l`

**→ expect-milestone:** `task-select:bl:0`

```
Select a task (↑/↓, Enter to run, type to search): bl

  › build echo build app
```

**← write:** `d`

**→ expect-milestone:** `task-select:bld:0`

```
Select a task (↑/↓, Enter to run, type to search): bSelect a task (↑/↓, Enter to run, type to search): bld

  › build echo build app
```

**← write-key:** `backspace`

**← write-key:** `backspace`

**→ expect-milestone:** `task-select:b:0`

```
Select a task (↑/↓, Enter to run, type to search): bSelect a task (↑/↓, Enter to run, type to search): bSelect a task (↑/↓, Enter to run, type to search): bSelect a task (↑/↓, Enter to run, type to search): b

  › build echo build app
```

**← write:** `l`

**→ expect-milestone:** `task-select:bl:0`

```
Select a task (↑/↓, Enter to run, type to search): bSelect a task (↑/↓, Enter to run, type to search): bSelect a task (↑/↓, Enter to run, type to search): bSelect a task (↑/↓, Enter to run, type to search): bl

  › build echo build app
```

**← write-key:** `enter`

```
Select a task (↑/↓, Enter to run, type to search): bSelect a task (↑/↓, Enter to run, type to search): bSelect a task (↑/↓, Enter to run, type to search): bSelect a task (↑/↓, Enter to run, type to search): bSelected task: build
~/packages/app$ echo build app ⊘ cache disabled
build app
```
