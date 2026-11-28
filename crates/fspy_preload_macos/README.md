## fspy_preload_macos

Dynamic library (`cdylib`) injected into traced macOS processes via
`DYLD_INSERT_LIBRARIES` using dyld's `__DATA,__interpose` section.

Exec calls are prepared in userland, reading the program to resolve `#!`, so
execute-only (`chmod 0111`) programs fail with `EACCES` under tracking.
