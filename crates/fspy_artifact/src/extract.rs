//! Extracting the artifacts of a binary built with the `sidecar` feature.

use std::{
    fs,
    io::{self, Write as _},
    ops::Range,
    path::{Path, PathBuf},
};

use crate::sidecar::{Slot, until_zero};

/// Copies `binary` and the artifacts it needs to `output_dir`, which can be
/// the folder it's already in, and returns the paths of the artifacts.
///
/// The copy no longer has the paths that the artifacts had when it was
/// compiled, and looks for them next to itself instead. Changing the binary
/// invalidates its signature, so sign it after this, not before. macOS only
/// runs signed binaries on Apple silicon, so on macOS the copy gets an ad-hoc
/// signature.
///
/// Run this right after building the binary, on the same machine: the
/// artifacts are copied from the build's output.
///
/// # Errors
///
/// Returns an error if the binary has no artifacts, or if they were already
/// extracted, or if a file can't be read or written. It can leave some of the
/// artifacts in `output_dir`, but not the binary.
pub fn extract(binary: &Path, output_dir: &Path) -> io::Result<Vec<PathBuf>> {
    let mut content = fs::read(binary).map_err(context(binary, "read"))?;
    let binary_name = binary.file_name().ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidInput, format!("{} isn't a file", binary.display()))
    })?;
    if content.starts_with(&UNIVERSAL_MACH_O) {
        return Err(io::Error::other(format!(
            "{} is a universal binary, whose architectures need different artifacts: extract each \
             architecture's binary, then join them, and their artifacts, with `lipo`",
            binary.display()
        )));
    }
    let slots = find_slots(&content)
        .map_err(|err| io::Error::other(format!("{}: {err}", binary.display())))?;

    fs::create_dir_all(output_dir).map_err(context(output_dir, "create"))?;
    let mut artifacts = Vec::new();
    for artifact in &slots.artifacts {
        let path = output_dir.join(&artifact.file_name);
        if path.file_name() == Some(binary_name) {
            return Err(io::Error::other(format!(
                "{} has the same name as an artifact it needs",
                binary.display()
            )));
        }
        let artifact_content =
            fs::read(&artifact.source).map_err(context(&artifact.source, "read"))?;
        write_artifact(&path, &artifact_content, artifact.executable)
            .map_err(context(&path, "write"))?;
        artifacts.push(path);
    }

    for offset in slots.offsets {
        content[offset + Slot::STATE_OFFSET] = Slot::EXTRACTED;
        content[source_range(offset)].fill(0);
    }
    let path = output_dir.join(binary_name);
    let permissions = fs::metadata(binary).map_err(context(binary, "read"))?.permissions();
    write_file(&path, &content, Some(permissions), |temp_path| {
        if is_mach_o(&content) { sign(temp_path, &path) } else { Ok(()) }
    })
    .map_err(context(&path, "write"))?;
    Ok(artifacts)
}

/// An artifact that a binary needs.
#[derive(Debug, PartialEq, Eq)]
struct SlotArtifact {
    file_name: String,
    source: PathBuf,
    executable: bool,
}

#[derive(Debug)]
struct Slots {
    /// Where the slots start in the binary.
    offsets: Vec<usize>,
    /// The artifacts of the slots, each once: the compiler can make copies of
    /// a slot.
    artifacts: Vec<SlotArtifact>,
}

fn find_slots(content: &[u8]) -> Result<Slots, String> {
    let offsets: Vec<usize> = memchr::memmem::find_iter(content, &Slot::MAGIC).collect();
    if offsets.is_empty() {
        return Err("it has no artifacts to extract. Was it built with the feature that ships \
                    them next to it?"
            .to_owned());
    }
    let mut artifacts: Vec<SlotArtifact> = Vec::new();
    for &offset in &offsets {
        let artifact = parse_slot(content, offset)?;
        match artifacts.iter().find(|other| other.file_name == artifact.file_name) {
            None => artifacts.push(artifact),
            Some(other) if *other == artifact => {}
            Some(other) => {
                return Err(format!(
                    "it has two artifacts named {}: {} and {}",
                    artifact.file_name,
                    other.source.display(),
                    artifact.source.display()
                ));
            }
        }
    }
    Ok(Slots { offsets, artifacts })
}

fn parse_slot(content: &[u8], offset: usize) -> Result<SlotArtifact, String> {
    let malformed = || format!("the artifact slot at offset {offset} is malformed");
    let slot = content.get(offset..offset + size_of::<Slot>()).ok_or_else(malformed)?;
    match slot[Slot::STATE_OFFSET] {
        Slot::NOT_EXTRACTED => {}
        Slot::EXTRACTED => return Err("its artifacts are already extracted".to_owned()),
        _ => return Err(malformed()),
    }
    let executable = match slot[Slot::EXECUTABLE_OFFSET] {
        0 => false,
        1 => true,
        _ => return Err(malformed()),
    };
    let file_name = until_zero(&slot[Slot::FILE_NAME_OFFSET..Slot::SOURCE_OFFSET])
        .map_err(|_| malformed())?
        .to_owned();
    let source = until_zero(&slot[source_range(0)]).map_err(|_| malformed())?;
    let source = PathBuf::from(source);
    if file_name.is_empty() {
        return Err(malformed());
    }
    if !source.is_absolute() {
        return Err(format!("the path of its artifact {file_name} isn't absolute"));
    }
    Ok(SlotArtifact { file_name, source, executable })
}

const fn source_range(slot_offset: usize) -> Range<usize> {
    let start = slot_offset + Slot::SOURCE_OFFSET;
    start..start + Slot::SOURCE_CAPACITY
}

/// Writes an artifact, unless the same one is already there: Windows can't
/// replace a DLL that's still loaded.
fn write_artifact(path: &Path, content: &[u8], executable: bool) -> io::Result<()> {
    #[cfg(unix)]
    let permissions = {
        use std::os::unix::fs::PermissionsExt as _;
        Some(fs::Permissions::from_mode(if executable { 0o755 } else { 0o644 }))
    };
    #[cfg(not(unix))]
    let permissions = {
        let _ = executable;
        None
    };
    if fs::read(path).is_ok_and(|existing| existing == content) {
        return permissions.map_or(Ok(()), |permissions| fs::set_permissions(path, permissions));
    }
    write_file(path, content, permissions, |_| Ok(()))
}

/// Writes a new file, runs `finish` on it, then moves it to `path`. A file
/// that's already there isn't written to: it can be running, or be a hard link
/// to a file of the build.
fn write_file(
    path: &Path,
    content: &[u8],
    permissions: Option<fs::Permissions>,
    finish: impl FnOnce(&Path) -> io::Result<()>,
) -> io::Result<()> {
    let dir = path.parent().expect("the path is a file name joined to a folder");
    let mut temp = tempfile::Builder::new().prefix(".fspy-artifact-").tempfile_in(dir)?;
    temp.write_all(content)?;
    let temp = temp.into_temp_path();
    if let Some(permissions) = permissions {
        fs::set_permissions(&temp, permissions)?;
    }
    finish(&temp)?;
    temp.persist(path).map_err(|err| err.error)
}

/// The start of a file with the Mach-O binaries of several architectures.
const UNIVERSAL_MACH_O: [u8; 4] = [0xca, 0xfe, 0xba, 0xbe];

fn is_mach_o(content: &[u8]) -> bool {
    // 64-bit little-endian.
    content.starts_with(&[0xcf, 0xfa, 0xed, 0xfe])
}

/// Replaces the signature of the Mach-O file at `path`, which will be moved to
/// `final_path`, with an ad-hoc one.
#[cfg(target_os = "macos")]
fn sign(path: &Path, final_path: &Path) -> io::Result<()> {
    let output = std::process::Command::new("/usr/bin/codesign")
        .args(["--force", "--sign", "-", "--preserve-metadata=entitlements", "--identifier"])
        // The default is made from the name of the file, a temporary one.
        .arg(final_path.file_stem().expect("the path has a file name"))
        .arg(path)
        .output()?;
    if output.status.success() {
        return Ok(());
    }
    Err(io::Error::other(format!(
        "codesign failed: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    )))
}

#[cfg(not(target_os = "macos"))]
fn sign(_path: &Path, _final_path: &Path) -> io::Result<()> {
    Err(io::Error::other("a macOS binary must be signed again, which needs macOS"))
}

fn context(path: &Path, action: &str) -> impl FnOnce(io::Error) -> io::Error {
    move |err| io::Error::new(err.kind(), format!("can't {action} {}: {err}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SOURCE: &str = if cfg!(windows) { r"C:\build\a.dll" } else { "/build/a.so" };

    fn bytes(slot: &Slot) -> &[u8] {
        // SAFETY: `Slot` is only bytes, with no padding.
        unsafe { std::slice::from_raw_parts(std::ptr::from_ref(slot).cast(), size_of::<Slot>()) }
    }

    fn error(content: &[u8]) -> String {
        find_slots(content).unwrap_err()
    }

    #[test]
    fn copies_of_a_slot_are_one_artifact() {
        let slot = Slot::new("a", SOURCE, true);
        let content = [b"start", bytes(&slot), b"middle", bytes(&slot)].concat();
        let slots = find_slots(&content).unwrap();
        assert_eq!(slots.offsets, [5, 11 + size_of::<Slot>()]);
        assert_eq!(
            slots.artifacts,
            [SlotArtifact { file_name: "a".into(), source: SOURCE.into(), executable: true }]
        );
    }

    #[test]
    fn different_artifacts_with_one_name_are_an_error() {
        let other = if cfg!(windows) { r"C:\other" } else { "/other" };
        let content =
            [bytes(&Slot::new("a", SOURCE, true)), bytes(&Slot::new("a", other, true))].concat();
        assert!(error(&content).starts_with("it has two artifacts named a: "));
    }

    #[test]
    fn universal_binaries_are_an_error() {
        let temp = tempfile::tempdir().unwrap();
        let binary = temp.path().join("app");
        let slot = Slot::new("a", SOURCE, true);
        fs::write(&binary, [&UNIVERSAL_MACH_O, bytes(&slot)].concat()).unwrap();
        let error = extract(&binary, temp.path()).unwrap_err().to_string();
        assert!(error.contains("app is a universal binary"), "{error}");
    }

    #[test]
    fn malformed_slots_are_an_error() {
        assert!(error(b"no slot").starts_with("it has no artifacts to extract"));

        let slot = Slot::new("a", SOURCE, true);
        let content = bytes(&slot);
        assert_eq!(
            error(&content[..content.len() - 1]),
            "the artifact slot at offset 0 is malformed"
        );
        for offset in [Slot::STATE_OFFSET, Slot::EXECUTABLE_OFFSET, Slot::FILE_NAME_OFFSET] {
            let mut content = content.to_vec();
            content[offset] = 0xff;
            assert_eq!(error(&content), "the artifact slot at offset 0 is malformed");
        }

        let relative = Slot::new("a", "build/a.so", true);
        assert_eq!(error(bytes(&relative)), "the path of its artifact a isn't absolute");
    }
}
