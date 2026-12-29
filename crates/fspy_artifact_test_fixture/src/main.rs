//! An executable that ships an artifact next to itself, for the tests in
//! `fspy_artifact_tests`. Prints the artifact's path, or the error.

use fspy_artifact::{Artifact, sidecar_artifact};

/// The tests replace the source path in the built executable, so any env var
/// with a path does.
const ARTIFACT: Artifact =
    sidecar_artifact!("from_executable.txt", "CARGO_MANIFEST_DIR", executable);

#[expect(clippy::print_stdout, reason = "the tests read it")]
fn main() {
    // The path must not depend on the folder that the artifact is used from.
    std::env::set_current_dir("/").expect("the root folder exists");
    match ARTIFACT.path("unused") {
        Ok(path) => print!("{}", path.to_str().expect("the path is UTF-8")),
        Err(err) => print!("error: {err}"),
    }
}
