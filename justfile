#!/usr/bin/env -S just --justfile

set windows-shell := ["powershell.exe", "-NoLogo", "-Command"]
set shell := ["bash", "-cu"]

_default:
  @just --list -u

alias r := ready

init:
  cargo binstall watchexec-cli cargo-insta typos-cli cargo-shear@1.11.1 cargo-autoinherit taplo-cli -y

ready:
  git diff --exit-code --quiet
  typos
  just fmt
  just check
  just test
  just lint
  just doc

watch *args='':
  watchexec --no-vcs-ignore {{args}}

fmt:
  cargo autoinherit
  cargo shear --fix
  cargo fmt --all
  pnpm exec vp fmt

check:
  cargo check --workspace --all-features --all-targets --locked

watch-check:
  just watch "'cargo check; cargo clippy'"

test:
  cargo test

# The second command checks the code that `fspy_artifact`'s `sidecar` feature replaces.
lint:
  cargo clippy --workspace --all-targets --all-features -- --deny warnings
  cargo clippy -p fspy_artifact --all-targets -- --deny warnings

lint-linux:
  cargo-zigbuild clippy --workspace --all-targets --all-features --target x86_64-unknown-linux-gnu -- --deny warnings
  cargo-zigbuild clippy -p fspy_artifact --all-targets --target x86_64-unknown-linux-gnu -- --deny warnings

# The last command checks the code that `std` replaces in the library that fspy
# injects.
lint-windows:
  cargo-xwin clippy --workspace --all-targets --all-features --target x86_64-pc-windows-msvc -- --deny warnings
  cargo-xwin clippy -p fspy_artifact --all-targets --target x86_64-pc-windows-msvc -- --deny warnings
  cargo-xwin clippy -p fspy_preload_windows --no-default-features --target x86_64-pc-windows-msvc -- --deny warnings

# The first command also links the library that fspy injects. Zig's linker, unlike
# Apple's, reports symbols that only unused code needs, such as the one that
# `fspy_os::no_global_alloc!` leaves undefined, so tell it not to.
# The second command checks the code that `std` replaces in that library.
lint-macos $CARGO_TARGET_AARCH64_APPLE_DARWIN_RUSTFLAGS='-D warnings -C link-arg=-Wl,-undefined,dynamic_lookup':
  cargo-zigbuild clippy --workspace --all-targets --all-features --target aarch64-apple-darwin -- --deny warnings
  cargo-zigbuild clippy -p fspy_preload_macos --no-default-features --target aarch64-apple-darwin -- --deny warnings

benchmark-fspy:
  cargo run --release -p fspy_benchmark

benchmark-cache-hit *args='':
  cargo build --release -p vt_bin
  cargo run --release -p vt_cache_hit_benchmark -- {{args}}

[unix]
doc:
  RUSTDOCFLAGS='-D warnings' cargo doc --no-deps --document-private-items

[windows]
doc:
  $Env:RUSTDOCFLAGS='-D warnings'; cargo doc --no-deps --document-private-items
