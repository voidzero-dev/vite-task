# vt_glob

Centralizes glob-matching semantics so every crate in the workspace matches
patterns the same way, instead of each call site reaching for an ad-hoc glob
engine with subtly different rules (separators, case sensitivity, negation).

Each use case has its own module and error type:

- **`env`** — environment-variable **name** matching. Names are flat strings,
  not paths, so this is backed by `globset` with path-separator handling
  disabled: `*`/`?`/`[...]`/`{a,b}` are plain-string wildcards, and matching is
  case-sensitive on Unix and case-insensitive on Windows (mirroring env lookup).
  Use `EnvGlob` for one literal pattern, or `EnvGlobSet` for a set with
  negation: a `!`-prefixed pattern excludes (e.g. `["VITE_*", "!VITE_SECRET"]`).
- **`package_name`** — package **name** matching for `--filter`. Names are flat
  strings, so as in pnpm `*` crosses the `/` of a scoped name: `*-utils` matches
  `@acme/my-utils`. Backed by `globset`, case-sensitive on every platform. Use
  `PackageNameGlob`.
- **`path`** — filesystem **path** matching, backed by `globstar`. Use
  `PathGlobSet` for a list, which matches what any of its patterns matches, or
  `PathGlob` for one pattern. A leading `!` is a literal character: a config that
  excludes with `!` is split into two lists first.
  `is_match` tests a file and `is_match_dir` a folder, which also matches a
  pattern that names it: `dist/**` matches the folder `dist`. `split_prefix` and
  `escape` split a pattern at its literal head and quote a path for use in one.
- **`walk`** — walking a folder for the files that path globs select. Use
  `PathGlobWalk`, backed by `globstar-walk`: it starts at each pattern's literal
  head, skips folders no pattern can reach or that are excluded whole, and
  yields symlinks without following them.

Keeping them behind one crate means a change to how, say, env names are matched
happens in exactly one place and applies everywhere — the runner's cache
fingerprinting, the IPC server's `getEnvs`, workspace package discovery, and so
on.
