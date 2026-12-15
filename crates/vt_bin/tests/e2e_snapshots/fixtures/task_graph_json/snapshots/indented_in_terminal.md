# indented_in_terminal

## `vt run --json`

```
{
  "$schema": "<schema>",
  "version": 1,
  "workspaceRoot": "<workspace>",
  "packages": {
    ".": {
      "name": "app"
    },
    "packages/lib": {
      "name": "lib"
    }
  },
  "tasks": {
    "build": {
      "package": ".",
      "name": "build",
      "source": "config",
      "command": "vtt print built",
      "dependsOn": [
        "packages/lib#build"
      ]
    },
    "packages/lib#build": {
      "package": "packages/lib",
      "name": "build",
      "source": "script",
      "command": "vtt print built lib"
    },
    "packages/lib#test": {
      "package": "packages/lib",
      "name": "test",
      "source": "config",
      "cwd": "packages",
      "command": "vtt print tested lib"
    }
  }
}
```
