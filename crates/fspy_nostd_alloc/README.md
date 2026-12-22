# fspy_nostd_alloc

Memory allocation for fspy code that runs inside tracked processes, where `malloc` can't be used.

fspy's code there runs in the middle of the program's own calls. If it runs in a signal handler that interrupted `malloc`, or in the child of a `fork()` made while another thread held `malloc`'s lock, taking that lock deadlocks the program. On Windows, the preload also runs under the loader lock, so it stays off the process heap. The Linux launcher has no `malloc` at all. [`fspy_nostd`](../fspy_nostd/README.md) describes these contexts. This crate adds allocation to its operations.

## Layers

| Layer              | What it does                                                                                                      |
| ------------------ | ----------------------------------------------------------------------------------------------------------------- |
| `bump_scope::Bump` | Hands out memory from chunks and frees it all when dropped.                                                       |
| `ChunkPool`        | One per process. Keeps up to 64 chunks of 64 KiB for reuse, so most intercepted calls allocate without a syscall. |
| `PageAllocator`    | Gets fresh pages from the kernel for each allocation: `mmap` on Unix, `VirtualAlloc` on Windows.                  |

Pick one of two bumps:

- `pooled_bump()` for memory that lives as long as one intercepted call. Its chunks return to the pool when it is dropped.
- `page_bump()` for memory that stays for the life of the process, such as the preload's decoded payload. It skips the pool, so its chunks never pass to another bump.

The crate also has what callers need to use them: `to_vec_in`, the owned C string `CString`, and allocating versions of `fspy_nostd` operations that return a path, such as `fs::getcwd`, `fs::readlinkat` and `query_process_image_name_in`.

## Callers

- `fspy_preload_linux`, `fspy_preload_macos` and `fspy_preload_windows` create the bumps.
- `fspy_client_unix`, `fspy_exec`, `fspy_shared`, `fspy_shared_unix` and `fspy_ipc_str` take the caller's allocator and use the helpers and C strings.
- `fspy` uses `query_process_image_name_in` on Windows.
- `fspy_elf_loader_test_launcher` uses `page_bump`.

## Rules

- **No locks, waiting, lazy initialization, thread-locals or global allocator.** The pool is a fixed array of atomic pointers, so a thread that disappears in the middle of an operation loses at most the chunk it held. Both allocators under it keep no state at all.
- **The pool must work before any constructor runs.** It is a `const`-initialized `static`.
- **Functions take the allocator as a parameter** instead of creating a bump themselves. The caller knows how long the memory must live.
- **A bump belongs to one thread.** Create one per call rather than sharing it. Its chunks may return to the pool from any thread.
- `ChunkPool` refuses alignments above 16 and passes requests over 64 KiB to the kernel. `bump-scope` doesn't export what it requests, so the test `bump_chunk_requests_fit_the_pool_gates` checks that its requests still fit. Run it when upgrading `bump-scope`.
- The chunk size and count set how much unused memory each tracked process can keep: 4 MiB now.
