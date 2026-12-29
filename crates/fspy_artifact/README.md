# fspy_artifact

Files that a binary needs on disk at runtime, for APIs that need a filesystem
path (`LoadLibrary`, `DYLD_INSERT_LIBRARIES`, helper binaries) rather than the
bytes you'd get from `include_bytes!`. They're embedded into the binary at
compile time, and written to the system temp dir when first needed. The on-disk
filename is content-addressed so repeated calls skip writing, multiple versions
coexist, and stale files are never mistaken for current ones. See the docs of
`Artifact` for details.
