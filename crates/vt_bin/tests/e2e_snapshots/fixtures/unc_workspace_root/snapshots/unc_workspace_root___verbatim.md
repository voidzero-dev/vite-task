# unc_workspace_root___verbatim

With the workspace reached through a network share in verbatim form (`\\?\UNC\localhost\C$\…`), files a task reads are tracked as inputs.

## `vtt unc-cwd --verbatim -- vt run read`

cache miss

```
$ vtt print-file src/main.ts
export const value = 1;
```

## `vtt replace-file-content src/main.ts 1 2`

edit the file the task read

```
```

## `vtt unc-cwd --verbatim -- vt run read`

cache miss, the edit is detected

```
$ vtt print-file src/main.ts ○ cache miss: 'src/main.ts' modified, executing
export const value = 2;
```
