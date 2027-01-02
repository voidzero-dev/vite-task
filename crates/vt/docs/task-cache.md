# Task Cache

Vite Task implements a caching system to avoid re-running tasks when their inputs haven't changed. This document describes the architecture, design decisions, and implementation details of the task cache system.

## Overview

The task cache system enables:

- **Incremental builds**: Only run tasks when inputs have changed
- **Cache history**: Each task keeps its last 8 results, so reverting an edit or switching back to a branch hits again
- **Content-based hashing**: Inputs are compared by content, not timestamps
- **Output replay**: Cached stdout/stderr are replayed exactly as originally produced
- **Configurable input**: Control which files are tracked for cache invalidation

### Cache history

The results of a task are stored under its identity, not under its command or inputs. For a task whose command is `echo $foo && echo $bar`, with `foo` in its `env`:

1. The user runs it with `foo=1`: both commands miss, run, and are cached. Each command of the `&&` chain has its own results.
2. The user runs it with `foo=2`: `echo $foo` compares its result with the current config, reports `env 'foo' changed`, runs, and stores a second result. `echo $bar` hits.
3. The user runs it with `foo=1` again: `echo $foo` hits the result of step 1.

Another task with the same command has its own results and hits none of these.

## Architecture

```
┌──────────────────────────────────────────────────────────────────────────────────────┐
│                     Task Execution Flow                                              │
├──────────────────────────────────────────────────────────────────────────────────────┤
│                                                                                      │
│  1. Task Request                                                                     │
│  ────────────────                                                                    │
│    app#build                                                                         │
│         │                                                                            │
│         ▼                                                                            │
│  2. Cache Key Generation                                                             │
│  ──────────────────────                                                              │
│    • Task identity (package, task name, position in the command, extra args)         │
│    • OS and CPU architecture                                                         │
│         │                                                                            │
│         ▼                                                                            │
│  3. Cache Lookup (SQLite)                                                            │
│  ────────────────────────                                                            │
│    ┌─────────────────┬──────────────────────┐──────────────────────────┐             │
│    │   Cache Hit     │   Cache Not Found    │  Cache Found but Miss    │             │
│    └────────┬────────┴─────────┬────────────┘──────────────────┬───────┘             │
│             │                  │                               │                     │
│             ▼                  ▼                               ▼                     │
│  4a. Validate Fingerprint   4b. Execute Task   ◀───── 4c. Report what changed       │
│  ────────────────────────   ────────────────                                        │
│    • Inputs unchanged?         • Run command                                         │
│    • Spawn config same?        • Monitor files (fspy)                                │
│                                • Capture stdout/stderr                               │
│             │                         │                                              │
│             ▼                         ▼                                              │
│  5a. Replay Outputs        5b. Store in Cache                                        │
│  ──────────────────        ──────────────────                                        │
│    • Write to stdout           • Save fingerprint                                    │
│    • Write to stderr           • Save outputs                                        │
│                                • Update database                                     │
│                                                                                      │
└──────────────────────────────────────────────────────────────────────────────────────┘
```

## Cache Entries

### 1. Cache Key

The key of a task's entries is the SHA-256 of the OS, the CPU architecture and the task's identity, an `ExecutionCacheKey`:

```rust
pub enum ExecutionCacheKey {
    UserTask {
        task_name: Str,
        command_item_index: usize,
        and_item_index: usize,
        extra_args: Arc<[Str]>,
        package_path: RelativePathBuf,
    },
    ExecAPI(Arc<[Str]>),
}
```

Everything else that a result depends on is in the entry, so a miss can say what changed:

```rust
struct CacheEntry {
    config: ExecutionConfig,
    value: CacheEntryValue,
}

pub struct ExecutionConfig {
    pub spawn_fingerprint: SpawnFingerprint,
    pub input_config: ResolvedGlobConfig,
    pub output_config: ResolvedGlobConfig,
}
```

An entry can only be a hit if its `config` equals the current one.

### 2. Spawn Fingerprint

The spawn fingerprint captures the complete execution context:

```rust
pub struct SpawnFingerprint {
    pub cwd: RelativePathBuf,
    pub program_fingerprint: ProgramFingerprint,
    pub args: Arc<[Str]>,
    pub env_fingerprints: EnvFingerprints,
}

pub struct EnvFingerprints {
    pub fingerprinted_envs: BTreeMap<Str, EnvValueHash>,
    pub untracked_env_config: Arc<[Str]>,
}

pub struct EnvValueHash([u8; 32]);

enum ProgramFingerprint {
    OutsideWorkspace { program_name: Str },
    InsideWorkspace { relative_program_path: RelativePathBuf },
}
```

This ensures cache invalidation when:

- Working directory changes (package location changes)
- Command or arguments change
- Declared environment variables differ (untracked envs don't affect cache)
- Program location changes (inside/outside workspace)

### 3. Environment Variable Impact on Cache

The `fingerprinted_envs` field in `EnvFingerprints` is crucial for cache correctness:

- Only includes env vars explicitly declared in the task's `env` array
- Does NOT include untracked envs (PATH, CI, etc.)
- These env var names and SHA-256 value hashes are part of each entry's `config`

When a task runs:

1. All env vars (including untracked) are available to the process
2. Only declared env vars affect whether the cache hits
3. If a declared env var changes to a value without a cached run, cache will miss
4. If an untracked env changes, cache will still hit

The `untracked_env_config` field stores env names (not values) — if the set of untracked env names changes, the cache invalidates, but value changes don't.

### 4. Cache Entry Value

The cached execution result:

```rust
struct CacheEntryValue {
    pub post_run_fingerprint: PostRunFingerprint,
    pub std_outputs: Arc<[StdOutput]>,
    pub duration: Duration,
    pub globbed_inputs: BTreeMap<RelativePathBuf, u64>,
    pub outputs: Option<Vec<RelativePathBuf>>,
}
```

`outputs` lists the files in the output archive, and is `None` if the run has no archive.

### 5. Input File Tracking

Vite Task uses `fspy` to monitor file system access during task execution:

```
┌──────────────────────────────────────────────────────────────┐
│                  File System Monitoring                      │
├──────────────────────────────────────────────────────────────┤
│                                                              │
│  Task Execution:                                             │
│  ──────────────                                              │
│    1. Start fspy monitoring                                  │
│    2. Execute task command                                   │
│    3. Capture accessed files                                 │
│    4. Stop monitoring                                        │
│         │                                                    │
│         ▼                                                    │
│  Fingerprint Generation:                                     │
│  ──────────────────────                                      │
│    For each accessed file:                                   │
│    • Check if file exists                                    │
│    • If file: Hash contents with xxHash3                     │
│    • If directory: Record structure                          │
│      (skipped if it's an empty folder the task made, or      │
│      holds only files the task wrote and such folders; a     │
│      listing leaves out such files and folders)              │
│    • If missing: Mark as NotFound                            │
│    • If it can't be opened: Mark as Unopenable               │
│         │                                                    │
│         ▼                                                    │
│  Path Fingerprint Types:                                     │
│  ──────────────────────                                      │
│    enum PathFingerprint {                                    │
│        NotFound,                   // File doesn't exist     │
│        Unopenable,                 // Socket, no access, …   │
│        FileContentHash(u64),       // xxHash3 of content     │
│        Folder(Option<DirListing>), // entries, ignored names │
│    }             ▲                                           │
│                  │                                           │
│  This value is `None` when fspy reports that the task is     │
│  opening a folder but not reading its entries. This can      │
│  happen when the opened folder is used as a dirfd for        │
│  `openat(2)`. In such case, the folder's entries don't need  │
│  to be fingerprinted.                                        │
│  Folders with empty entries fingerprinted are represented as │
│  `Folder(Some(_))` with empty `entries`.                     │
│                                                              │
└──────────────────────────────────────────────────────────────┘
```

### 6. Inputs Configuration

The `input` field under a task's `cache` controls which files are tracked for cache fingerprinting:

```json
{
  "tasks": {
    "build": {
      "cache": {
        "input": ["src/**", "!dist/**", { "auto": true }]
      }
    }
  }
}
```

- **Omitted** (default): `[{auto: true}]` — automatically tracks which files the task reads via `fspy`
- **`[]`** (empty array): disables file tracking entirely
- **Glob patterns** (e.g. `"src/**"`): select specific files
- **`{auto: true}`**: enables automatic file tracking
- **Negative patterns** (e.g. `"!dist/**"`): exclude matched files, and matching entries of the folders the task lists

See [inputs.md](../../../docs/inputs.md) for full details.

### 7. Fingerprint Validation

A task's entries are checked newest first, each entry's config before the rest, and the first valid one is the hit. If none is valid, the newest entry with the current config says which file or env changed, or, if all have other configs, the newest entry says how the config changed. Checking an entry can't fail: an automatically tracked input that can't be opened or read counts as changed, unless it couldn't be opened after the run either. A file that an `input` glob matches is hashed before any entry is checked, so the lookup still fails if it can't be read.

An entry is a hit only if it can be used. The last step of the lookup opens its output archive, and the hit is restored from that open file right away, so another `vp run` can delete the entry meanwhile. If the archive can't be opened, or the lookup reaches an entry that doesn't decode, it's a miss: the lookup goes on with the remote cache, and otherwise the task runs and stores a new entry. Older local entries aren't tried after one that doesn't decode, since replaying them could leave its output files behind. In the remote cache, such an entry is skipped, and it can be the miss reason. If restoring the outputs fails partway, the task fails instead of running over them.

A miss lists every change it found, sorted by kind and then by name or path. The file check stops at the first changed file:

```rust
pub enum Change {
    Program { from: Str, to: Str },
    Args { from: Arc<[Str]>, to: Arc<[Str]> },
    Cwd { from: RelativePathBuf, to: RelativePathBuf },
    InputConfig,
    OutputConfig,
    UntrackedEnvAdded { name: Str },
    UntrackedEnvRemoved { name: Str },
    Env { mismatch: EnvMismatch, source: EnvSource },
    File { kind: InputChangeKind, path: RelativePathBuf },
}

pub enum InputChangeKind {
    ContentModified,
    Added,
    Removed,
}
```

A hit unpacks the entry's output archive over the worktree and removes nothing. So in the local cache, a valid entry is a hit only if its `outputs` include those of every newer entry of the task with the same config. Otherwise, going back would leave files of the newer runs next to the restored ones, such as `dist/index-<hash>.js`. The task runs instead, without asking the remote cache, and stores another entry. If a newer run deleted an output that the entry's run left alone, the output stays missing. Files that another task wrote to the same folder can also stay behind, even if it runs the same command.

## Cache Storage

### Storage Backend

Vite Task uses SQLite with WAL (Write-Ahead Logging) mode for cache storage:

```rust
// Database initialization
let conn = Connection::open(cache_path)?;
conn.pragma_update(None, "journal_mode", "WAL")?;  // Better concurrency
conn.pragma_update(None, "synchronous", "NORMAL")?; // Balance speed/safety
```

### Database Schema

```sql
CREATE TABLE records (
    id INTEGER PRIMARY KEY,
    key BLOB NOT NULL,            -- SHA-256 of the platform and the task identity
    archive TEXT,                 -- File name of the output archive, if it has one
    last_used_ms INTEGER NOT NULL, -- Orders the records of a key
    value BLOB NOT NULL           -- Encoded CacheEntry; last, as it can be large
);
CREATE INDEX records_by_key ON records (key, last_used_ms);
```

A key keeps 8 records. Storing a record or hitting it sets its last-used time, always to more than that of the key's other records, and storing a ninth one deletes the least recently used record and its archive. The archives are in the same folder as the database.

### Serialization

Cache entries are serialized with `wincode` and compressed with zstd.

## Cache Operations

### Cache Hit Flow

```
┌──────────────────────────────────────────────────────────────┐
│                      Cache Hit Process                       │
├──────────────────────────────────────────────────────────────┤
│                                                              │
│  1. Generate Cache Key                                       │
│  ─────────────────────                                       │
│    SHA-256(OS, architecture, ExecutionCacheKey::UserTask {   │
│        task_name: "build",                                   │
│        package_path: "packages/app",                         │
│        ...                                                   │
│    })                                                        │
│         │                                                    │
│         ▼                                                    │
│  2. Query Cache                                              │
│  ──────────────                                              │
│    SELECT id, value, archive FROM records WHERE key = ?1     │
│    ORDER BY last_used_ms DESC                                │
│         │                                                    │
│         ▼                                                    │
│  3. Validate Entries, Newest First                           │
│  ─────────────────────────────────                           │
│    • Compare the config                                      │
│    • Check input file hashes                                 │
│    • Detect file content changes, additions, removals        │
│    • Check that no newer run's outputs would be left behind  │
│    • Open the output archive                                 │
│         │                                                    │
│         ▼                                                    │
│  4. Replay Outputs                                          │
│  ─────────────────                                           │
│    • Write to stdout/stderr                                  │
│    • Preserve original order                                 │
│                                                              │
└──────────────────────────────────────────────────────────────┘
```

### Cache Miss and Storage

```
┌──────────────────────────────────────────────────────────────┐
│                    Cache Miss Process                        │
├──────────────────────────────────────────────────────────────┤
│                                                              │
│  1. Execute Task with Monitoring                             │
│  ───────────────────────────────                             │
│    • Start fspy file monitoring                              │
│    • Capture stdout/stderr                                   │
│    • Execute command                                         │
│    • Stop monitoring                                         │
│         │                                                    │
│         ▼                                                    │
│  2. Generate Post-Run Fingerprint                           │
│  ─────────────────────────────────                           │
│    • Hash all accessed files                                 │
│    • Record file system access patterns                     │
│         │                                                    │
│         ▼                                                    │
│  3. Create CacheEntry                                        │
│  ────────────────────────────                                │
│    CacheEntry {                                              │
│        config,                                               │
│        value: CacheEntryValue {                              │
│            post_run_fingerprint,                             │
│            std_outputs,                                      │
│            duration,                                         │
│            globbed_inputs,                                   │
│            outputs,                                          │
│        },                                                    │
│    }                                                         │
│         │                                                    │
│         ▼                                                    │
│  4. Store in Database                                        │
│  ────────────────────                                        │
│    INSERT INTO records                                       │
│    DELETE the least recently used one of more than 8         │
│                                                              │
└──────────────────────────────────────────────────────────────┘
```

## Cache Invalidation

### Automatic Invalidation

A cache entry doesn't match when:

1. **Command changes**: Different command, arguments, or working directory
2. **Package location changes**: Working directory (`cwd`) in spawn fingerprint changes
3. **Environment changes**: Modified declared environment variables (untracked env values don't affect cache)
4. **Untracked env config changes**: Untracked environment names added/removed from configuration
5. **Input files change**: Content hash differs (detected via xxHash3)
6. **File structure changes**: Files added, removed, or type changed
7. **Input config changes**: The `input` configuration itself changes

## Configuration

### Cache Location

The cache database is stored at `node_modules/.vite/task-cache` in the workspace root.

### Global Cache Control

The root `vite-task.json` can configure caching for the entire workspace:

```json
{
  "cache": true,
  "tasks": { ... }
}
```

- `true` — enables caching for both scripts and tasks
- `false` — disables all caching
- `{ "scripts": false, "tasks": true }` — default; tasks are cached but package.json scripts are not
- `{ "scripts": true, "tasks": true }` — cache everything

### Task-Level Cache Control

Individual tasks can enable or disable caching, and configure it with a `cache` object:

```json
{
  "tasks": {
    "build": {
      "command": "tsc && rollup -c",
      "cache": true,
      "dependsOn": ["lint"]
    },
    "test": {
      "command": "vitest run",
      "cache": {
        "env": ["NODE_ENV"],
        "untrackedEnv": ["CI"],
        "input": ["src/**", "!dist/**"],
        "output": ["coverage/**"]
      }
    },
    "deploy": {
      "command": "deploy-script.sh",
      "cache": false
    }
  }
}
```

- Omitted, `true`, or `{}` — caching enabled with default settings
- `false` — caching disabled
- An object — caching enabled with the given `env`, `untrackedEnv`, `input`, and `output`

### CLI Cache Override

The `--cache` and `--no-cache` flags override all cache configuration for a single run:

```bash
vp run --no-cache build    # force cache off
vp run --cache build       # force cache on (even for scripts)
```

## Output Capture and Replay

### Output Capture During Execution

Outputs are captured exactly as produced:

- Preserves order of stdout/stderr interleaving
- Handles binary output (e.g., from tools that output progress bars)
- Maintains ANSI color codes and formatting

### Output Replay on Cache Hit

When a task hits cache, outputs are replayed exactly:

```
┌──────────────────────────────────────────────────────────────┐
│                    Output Replay                             │
├──────────────────────────────────────────────────────────────┤
│                                                              │
│  Cached Outputs:                                             │
│  ──────────────                                              │
│    [                                                         │
│      StdOutput { kind: StdOut, "Compiling..." },             │
│      StdOutput { kind: StdErr, "Warning: ..." },             │
│      StdOutput { kind: StdOut, "✓ Build complete" }          │
│    ]                                                         │
│         │                                                    │
│         ▼                                                    │
│  Replay Process:                                             │
│  ──────────────                                              │
│    1. Write "Compiling..." to stdout                         │
│    2. Write "Warning: ..." to stderr                         │
│    3. Write "✓ Build complete" to stdout                     │
│         │                                                    │
│         ▼                                                    │
│  Result: Identical output as original execution              │
│                                                              │
└──────────────────────────────────────────────────────────────┘
```

## Performance Optimizations

### Fast Hashing with xxHash3

Vite Task uses xxHash3 for file content hashing, providing excellent performance (~10GB/s on modern CPUs).

### File System Monitoring

Instead of scanning all possible input files, `fspy` monitors actual file access:

```
Traditional Approach:
  Scan all src/**/*.ts files → Hash everything
  Problem: Hashes files never accessed

Vite Task Approach:
  Monitor with fspy → Hash only accessed files
  Benefit: Minimal work, accurate dependencies
```

### SQLite Optimizations

- WAL mode for better concurrency
- Balanced durability for performance
- Prepared/cached statements for efficiency

### Binary Serialization

Using `wincode` for compact, fast serialization with direct storage without text conversion.

## Best Practices

### 1. Deterministic Commands

Ensure commands produce identical outputs for identical inputs:

```json
// ✅ Good: Deterministic output
{
  "tasks": {
    "build": {
      "command": "tsc && echo Build complete"
    }
  }
}
```

### 2. Disable Cache for Side Effects

A hit restores a task's output files and replays its output, and nothing else. A task that deploys, or writes outside the workspace, doesn't do so again when its inputs go back to an earlier state:

```json
{
  "tasks": {
    "deploy": {
      "command": "deploy-to-production.sh",
      "cache": false
    }
  }
}
```

### 3. Use `input` for Precise Cache Control

```json
{
  "tasks": {
    "build": {
      "cache": {
        "input": ["src/**", "tsconfig.json", "!src/**/*.test.ts"]
      }
    }
  }
}
```

### 4. Compound Commands for Granular Caching

```json
{
  "scripts": {
    "build": "tsc && rollup -c && terser dist/bundle.js"
  }
}
```

Each `&&` separated command is cached independently. If only terser config changes, TypeScript and rollup will hit cache.

## Implementation Reference

### Core Cache Components

```
crates/vt/src/session/
├── cache/
│   ├── mod.rs            # ExecutionCache, CacheEntry, ExecutionConfig, CacheEntryValue, Change
│   ├── entries.rs        # Cache key, encoding entries
│   ├── validation.rs     # Checking entries, miss reasons
│   ├── local.rs          # The local database and lookup
│   ├── archive.rs        # Creating and unpacking output archives
│   ├── remote.rs         # The remote cache
│   └── display.rs        # Cache status display formatting
├── execute/
│   ├── mod.rs            # execute_spawn, SpawnOutcome
│   ├── fingerprint.rs    # PostRunFingerprint, PathFingerprint, DirEntryKind
│   └── spawn.rs          # spawn_with_tracking, fspy integration
└── reporter/
    └── mod.rs            # Reporter traits for cache hit/miss display

crates/vt_plan/src/
├── cache_metadata.rs     # ExecutionCacheKey, SpawnFingerprint, ProgramFingerprint, CacheMetadata
├── envs.rs               # EnvFingerprints
└── plan.rs               # Planning logic
```
