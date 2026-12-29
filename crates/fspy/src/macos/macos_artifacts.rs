use fspy_artifact::{Artifact, artifact};

pub const COREUTILS_BINARY: Artifact =
    artifact!("coreutils", "FSPY_MACOS_ARTIFACT_COREUTILS", executable);
pub const OILS_BINARY: Artifact =
    artifact!("oils_for_unix", "FSPY_MACOS_ARTIFACT_OILS_FOR_UNIX", executable);

#[cfg(test)]
mod tests {
    use std::{process::Command, str::from_utf8};

    use fspy_protocol::macos::COREUTILS_FUNCTIONS;

    use super::*;

    #[test]
    fn coreutils_functions() {
        let coreutils_path = COREUTILS_BINARY.path("fspy").unwrap();
        let output = Command::new(coreutils_path).arg("--list").output().unwrap();
        let mut expected_functions: Vec<&str> = output
            .stdout
            .split(|byte| *byte == b'\n')
            .filter_map(|line| {
                let line = line.trim_ascii();
                if line.is_empty() { None } else { Some(from_utf8(line).unwrap()) }
            })
            .collect();
        let mut actual_functions: Vec<&str> =
            COREUTILS_FUNCTIONS.iter().copied().map(|f| from_utf8(f).unwrap()).collect();

        expected_functions.sort_unstable();
        actual_functions.sort_unstable();
        assert_eq!(expected_functions, actual_functions);
    }
}
