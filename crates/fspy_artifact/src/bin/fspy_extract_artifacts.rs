//! Copies the artifacts of a binary built with the `sidecar` feature next to
//! it. See [`fspy_artifact::extract::extract`].

use std::{env, path::PathBuf, process::ExitCode};

#[expect(clippy::print_stdout, clippy::print_stderr, reason = "the output of a command")]
fn main() -> ExitCode {
    let args: Vec<PathBuf> = env::args_os().skip(1).map(PathBuf::from).collect();
    let [binary, output_dir] = args.as_slice() else {
        eprintln!(
            "usage: fspy_extract_artifacts <binary> <output-dir>\n\n\
             Copies <binary>, and the files it needs next to it, to <output-dir>, which can be \
             the folder it's in."
        );
        return ExitCode::from(2);
    };
    match fspy_artifact::extract::extract(binary, output_dir) {
        Ok(artifacts) => {
            for artifact in artifacts {
                println!("{}", artifact.display());
            }
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::FAILURE
        }
    }
}
