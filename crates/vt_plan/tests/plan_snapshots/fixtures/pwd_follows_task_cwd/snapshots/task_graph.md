# task graph

```mermaid
flowchart TD
  task_0["<workspace>/#where-root"]
  task_1["<workspace>/packages/a#where"]
  task_2["<workspace>/packages/a#where-cd"]
  task_3["<workspace>/packages/a#where-prefix"]
  task_4["<workspace>/packages/a#where-sub"]
  task_5["<workspace>/packages/a#where-uncached"]
```

## `<workspace>/#where-root`

```json
{
  "task_display": {
    "package_name": "pwd-follows-task-cwd",
    "task_name": "where-root",
    "package_path": "<workspace>/"
  },
  "resolved_config": {
    "commands": [
      "vtt print-env PWD"
    ],
    "resolved_options": {
      "cwd": "<workspace>/",
      "cache_config": {
        "remote_cache_allowed": true,
        "env_config": {
          "fingerprinted_envs": [],
          "untracked_env": [
            "<default untracked envs>"
          ]
        },
        "input_config": {
          "includes_auto": true,
          "positive_globs": [],
          "negative_globs": []
        },
        "output_config": {
          "includes_auto": true,
          "positive_globs": [],
          "negative_globs": []
        }
      }
    }
  },
  "source": "TaskConfig"
}
```

## `<workspace>/packages/a#where`

```json
{
  "task_display": {
    "package_name": "a",
    "task_name": "where",
    "package_path": "<workspace>/packages/a"
  },
  "resolved_config": {
    "commands": [
      "vtt print-env PWD"
    ],
    "resolved_options": {
      "cwd": "<workspace>/packages/a",
      "cache_config": {
        "remote_cache_allowed": true,
        "env_config": {
          "fingerprinted_envs": [],
          "untracked_env": [
            "<default untracked envs>"
          ]
        },
        "input_config": {
          "includes_auto": true,
          "positive_globs": [],
          "negative_globs": []
        },
        "output_config": {
          "includes_auto": true,
          "positive_globs": [],
          "negative_globs": []
        }
      }
    }
  },
  "source": "TaskConfig"
}
```

## `<workspace>/packages/a#where-cd`

```json
{
  "task_display": {
    "package_name": "a",
    "task_name": "where-cd",
    "package_path": "<workspace>/packages/a"
  },
  "resolved_config": {
    "commands": [
      "cd sub && vtt print-env PWD"
    ],
    "resolved_options": {
      "cwd": "<workspace>/packages/a",
      "cache_config": {
        "remote_cache_allowed": true,
        "env_config": {
          "fingerprinted_envs": [],
          "untracked_env": [
            "<default untracked envs>"
          ]
        },
        "input_config": {
          "includes_auto": true,
          "positive_globs": [],
          "negative_globs": []
        },
        "output_config": {
          "includes_auto": true,
          "positive_globs": [],
          "negative_globs": []
        }
      }
    }
  },
  "source": "TaskConfig"
}
```

## `<workspace>/packages/a#where-prefix`

```json
{
  "task_display": {
    "package_name": "a",
    "task_name": "where-prefix",
    "package_path": "<workspace>/packages/a"
  },
  "resolved_config": {
    "commands": [
      "PWD=/custom vtt print-env PWD"
    ],
    "resolved_options": {
      "cwd": "<workspace>/packages/a",
      "cache_config": {
        "remote_cache_allowed": true,
        "env_config": {
          "fingerprinted_envs": [],
          "untracked_env": [
            "<default untracked envs>"
          ]
        },
        "input_config": {
          "includes_auto": true,
          "positive_globs": [],
          "negative_globs": []
        },
        "output_config": {
          "includes_auto": true,
          "positive_globs": [],
          "negative_globs": []
        }
      }
    }
  },
  "source": "TaskConfig"
}
```

## `<workspace>/packages/a#where-sub`

```json
{
  "task_display": {
    "package_name": "a",
    "task_name": "where-sub",
    "package_path": "<workspace>/packages/a"
  },
  "resolved_config": {
    "commands": [
      "vtt print-env PWD"
    ],
    "resolved_options": {
      "cwd": "<workspace>/packages/a/sub",
      "cache_config": {
        "remote_cache_allowed": true,
        "env_config": {
          "fingerprinted_envs": [],
          "untracked_env": [
            "<default untracked envs>"
          ]
        },
        "input_config": {
          "includes_auto": true,
          "positive_globs": [],
          "negative_globs": []
        },
        "output_config": {
          "includes_auto": true,
          "positive_globs": [],
          "negative_globs": []
        }
      }
    }
  },
  "source": "TaskConfig"
}
```

## `<workspace>/packages/a#where-uncached`

```json
{
  "task_display": {
    "package_name": "a",
    "task_name": "where-uncached",
    "package_path": "<workspace>/packages/a"
  },
  "resolved_config": {
    "commands": [
      "vtt print-env PWD"
    ],
    "resolved_options": {
      "cwd": "<workspace>/packages/a",
      "cache_config": null
    }
  },
  "source": "TaskConfig"
}
```

