# fspy_subprocess_test

Provides the `command_for_fn!` macro for running functions in separate processes during tests.

Both the `fspy` crates and the `vt_*` crates use it as a dev-dependency.

## Usage

To use `command_for_fn!`, you need to add `ctor` as a dependency (usually dev-dependency for tests):

```toml
[dev-dependencies]
ctor = { workspace = true }
fspy_subprocess_test = { workspace = true }
```

Then use the macro in your tests:

```rust
use fspy_subprocess_test::command_for_fn;

let cmd = command_for_fn!(42u32, |arg: u32| {
    println!("{}", arg);
});

// Convert to std::process::Command and execute
let output = std::process::Command::from(cmd).output().unwrap();
```
