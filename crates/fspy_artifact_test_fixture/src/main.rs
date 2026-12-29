//! An executable that ships an artifact next to itself, for the tests in
//! `fspy_artifact_tests`. Prints the artifact's path, or the error.

use fspy_artifact::{Artifact, Slot};

/// What `artifact!` makes with the `sidecar` feature, which isn't on here because
/// it would apply to every crate that Cargo builds with this one. The tests
/// replace the source path in the built executable, so any path does.
static SLOT: Slot = Slot::new("from_executable.txt", env!("CARGO_MANIFEST_DIR"), true);

#[expect(clippy::print_stdout, reason = "the tests read it")]
fn main() {
    // The path must not depend on the folder that the artifact is used from.
    std::env::set_current_dir("/").expect("the root folder exists");
    match Artifact::sidecar(&SLOT).path("unused") {
        Ok(path) => print!("{}", path.to_str().expect("the path is UTF-8")),
        Err(err) => print!("error: {err}"),
    }
}
