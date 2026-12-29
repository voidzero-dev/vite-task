use fspy_artifact::{Artifact, artifact};

pub const DARWIN_UTILS_BINARY: Artifact =
    artifact!("darwin_utils", "FSPY_MACOS_ARTIFACT_DARWIN_UTILS", executable);
pub const OILS_BINARY: Artifact =
    artifact!("oils_for_unix", "FSPY_MACOS_ARTIFACT_OILS_FOR_UNIX", executable);

#[cfg(test)]
mod tests {
    use std::{process::Command, str::from_utf8};

    use fspy_protocol::macos::DARWIN_UTILS_TOOLS;

    use super::*;

    #[test]
    fn darwin_utils_tools() {
        let darwin_utils_path = DARWIN_UTILS_BINARY.path("fspy").unwrap();
        let output = Command::new(darwin_utils_path).arg("--list").output().unwrap();
        let mut expected_tools: Vec<&str> = output
            .stdout
            .split(|byte| *byte == b'\n')
            .filter_map(|line| {
                let line = line.trim_ascii();
                if line.is_empty() { None } else { Some(from_utf8(line).unwrap()) }
            })
            .collect();
        let mut actual_tools: Vec<&str> =
            DARWIN_UTILS_TOOLS.iter().copied().map(|f| from_utf8(f).unwrap()).collect();

        expected_tools.sort_unstable();
        actual_tools.sort_unstable();
        assert_eq!(expected_tools, actual_tools);
    }
}
