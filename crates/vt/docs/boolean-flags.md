# Boolean Flags in Vite Task

This document describes how boolean flags work in `vp` commands.

## Available Boolean Flags

### Run Command Flags

- `--recursive` / `-r` — Run task in all packages in the workspace
- `--transitive` / `-t` — Run task in the current package and its transitive dependencies
- `--workspace-root` / `-w` — Run task in the workspace root package
- `--ignore-depends-on` — Skip explicit `dependsOn` dependencies
- `--if-present` — Exit successfully without running anything when no selected package has the task
- `--verbose` / `-v` — Show full detailed summary after execution
- `--cache` / `--no-cache` — Force caching on or off for all tasks and scripts

### Negation Pattern

The `--cache` flag supports a `--no-cache` negation form. When `--no-cache` is used, caching is explicitly disabled for all tasks in that run:

```bash
# Force caching off
vp run --no-cache build

# Force caching on (even for scripts that default to uncached)
vp run --cache build
```

The positive and negative forms are mutually exclusive — you cannot use both `--cache` and `--no-cache` in the same command.

## Examples

Flags go before the task name. Anything after the task name is passed to the task, so `vp run build -r` runs `build` in the current package with `-r` appended to its command.

```bash
# Recursive build (all packages in dependency order)
vp run -r build

# Current package + transitive dependencies
vp run -t build

# Run in workspace root
vp run -w build

# Skip explicit dependsOn edges
vp run --ignore-depends-on build

# Succeed without running anything if no selected package has `lint`
vp run --if-present lint

# Verbose output
vp run -v build

# Force caching off for this run
vp run --no-cache build
```

## Implementation Details

The flags use clap's argument parsing. The `--cache`/`--no-cache` pair uses clap's `conflicts_with` attribute to ensure they cannot be used together.
