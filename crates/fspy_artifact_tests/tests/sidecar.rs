//! Extracts the artifacts of the binaries of `fspy_artifact_test_fixture`, then
//! checks that the binaries find them.

#![expect(
    clippy::significant_drop_tightening,
    reason = "a test holds `RUNNING`, which is in `Build`, until its end"
)]

use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::{Mutex, MutexGuard, PoisonError},
};

use fspy_artifact::{Slot, extract::extract};
use tempfile::TempDir;

// Embedded, since the tests can run on another machine than they were built on,
// without the files of the build.
const EXECUTABLE: &[u8] = include_bytes!(env!("CARGO_BIN_FILE_FSPY_ARTIFACT_TEST_FIXTURE"));
const CDYLIB: &[u8] = include_bytes!(env!("CARGO_CDYLIB_FILE_FSPY_ARTIFACT_TEST_FIXTURE"));

/// Makes `source` the file that the artifact in the built `binary` is copied
/// from.
fn with_source(binary: &[u8], source: &Path) -> Vec<u8> {
    let mut binary = binary.to_vec();
    let slots: Vec<usize> = (0..binary.len())
        .filter(|&offset| {
            binary[offset] == Slot::MAGIC[0] && binary[offset..].starts_with(&Slot::MAGIC)
        })
        .collect();
    assert_ne!(slots, [0; 0]);
    let source = source.to_str().unwrap().as_bytes();
    for slot in slots {
        let field = &mut binary[slot + Slot::SOURCE_OFFSET..][..Slot::SOURCE_CAPACITY];
        field.fill(0);
        field[..source.len()].copy_from_slice(source);
    }
    binary
}

/// Held by each test. Linux doesn't run a file that any process has open for
/// writing, and a process that another test starts meanwhile has, for a moment,
/// every file open that this one is writing.
static RUNNING: Mutex<()> = Mutex::new(());

struct Build {
    /// Canonical, like the paths that binaries report on Unix.
    root: PathBuf,
    binary: PathBuf,
    source: PathBuf,
    _temp: TempDir,
    _running: MutexGuard<'static, ()>,
}

/// Puts `binary` in a folder like a build's, with an artifact elsewhere.
fn build(name: &str, binary: &[u8]) -> Build {
    // A test that failed doesn't affect the others.
    let running = RUNNING.lock().unwrap_or_else(PoisonError::into_inner);
    let temp = tempfile::tempdir().unwrap();
    let root =
        if cfg!(windows) { temp.path().to_owned() } else { fs::canonicalize(temp.path()).unwrap() };
    let source = root.join("source");
    fs::write(&source, "hello").unwrap();
    let dir = root.join("build");
    fs::create_dir(&dir).unwrap();
    let path = dir.join(name);
    fs::write(&path, with_source(binary, &source)).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    }
    Build { root, binary: path, source, _temp: temp, _running: running }
}

fn build_executable() -> Build {
    let name = if cfg!(windows) { "app.exe" } else { "app" };
    build(name, EXECUTABLE)
}

/// What the executable gets as the path of its artifact.
fn run(executable: &Path) -> String {
    let output = Command::new(executable).output().unwrap();
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn executable_finds_its_artifact() {
    let build = build_executable();
    let output_dir = build.root.join("dist");
    let artifact = output_dir.join("from_executable.txt");
    assert_eq!(extract(&build.binary, &output_dir).unwrap(), [artifact.as_path()]);

    assert_eq!(fs::read(&artifact).unwrap(), b"hello");
    let executable = output_dir.join(build.binary.file_name().unwrap());
    let content = fs::read(&executable).unwrap();
    let source = build.source.to_str().unwrap().as_bytes();
    assert!(!content.windows(source.len()).any(|window| window == source));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&artifact), 0o755);
        assert_eq!(mode(&executable), 0o755);
    }

    // Nothing depends on the folders that the files were built or extracted in.
    let moved = build.root.join("moved");
    fs::rename(&output_dir, &moved).unwrap();
    fs::rename(&build.source, build.root.join("unused")).unwrap();
    let executable = moved.join(executable.file_name().unwrap());
    assert_eq!(Path::new(&run(&executable)), moved.join("from_executable.txt"));
}

#[test]
fn extracting_in_place_keeps_hard_links_of_the_binary() {
    let build = build_executable();
    let dir = build.binary.parent().unwrap();
    // Cargo links the final binary to one in `deps`.
    let link = build.root.join("link");
    fs::hard_link(&build.binary, &link).unwrap();
    let before = fs::read(&link).unwrap();

    extract(&build.binary, dir).unwrap();
    assert!(fs::read(&link).unwrap() == before);
    assert_eq!(Path::new(&run(&build.binary)), dir.join("from_executable.txt"));

    let error = extract(&build.binary, dir).unwrap_err().to_string();
    assert!(error.ends_with("its artifacts are already extracted"), "{error}");

    // Building again replaces the binary, not the artifacts.
    fs::remove_file(&build.binary).unwrap();
    fs::copy(&link, &build.binary).unwrap();
    fs::write(&build.source, "hello again").unwrap();
    extract(&build.binary, dir).unwrap();
    assert_eq!(fs::read(dir.join("from_executable.txt")).unwrap(), b"hello again");
    assert_eq!(Path::new(&run(&build.binary)), dir.join("from_executable.txt"));
}

#[test]
fn problems_are_reported() {
    let build = build_executable();
    // As Cargo built it: macOS doesn't run the changed one, whose signature is
    // invalid until it's extracted.
    fs::write(&build.binary, EXECUTABLE).unwrap();
    let error = run(&build.binary);
    assert!(error.contains("aren't extracted: run `fspy_extract_artifacts`"), "{error}");
    fs::write(&build.binary, with_source(EXECUTABLE, &build.source)).unwrap();

    let output_dir = build.root.join("dist");
    extract(&build.binary, &output_dir).unwrap();
    let executable = output_dir.join(build.binary.file_name().unwrap());
    let artifact = output_dir.join("from_executable.txt");

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(&artifact, fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(
            run(&executable),
            format!(
                "error: {}, which {} runs, isn't executable",
                artifact.display(),
                executable.display()
            )
        );
    }

    fs::remove_file(&artifact).unwrap();
    let error = run(&executable);
    let expected = format!("error: {}, which {} needs: ", artifact.display(), executable.display());
    assert!(error.starts_with(&expected), "{error}");

    fs::remove_file(&build.source).unwrap();
    let output_dir = build.root.join("dist2");
    let error = extract(&build.binary, &output_dir).unwrap_err().to_string();
    assert!(error.starts_with(&format!("can't read {}: ", build.source.display())), "{error}");
    assert!(!output_dir.join(build.binary.file_name().unwrap()).exists());
}

/// The executable changes the current folder before it looks for its artifact.
#[cfg(unix)]
#[test]
fn executable_started_by_a_relative_path_finds_its_artifact() {
    let build = build_executable();
    let output_dir = build.root.join("dist");
    extract(&build.binary, &output_dir).unwrap();
    let output = Command::new("/bin/sh")
        .args(["-c", "cd \"$1\" && ./app", "sh"])
        .arg(&output_dir)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let found = String::from_utf8(output.stdout).unwrap();
    assert_eq!(Path::new(&found), output_dir.join("from_executable.txt"));
}

#[test]
fn symlink_to_the_executable_finds_the_artifact_next_to_the_file() {
    let build = build_executable();
    let output_dir = build.root.join("dist");
    extract(&build.binary, &output_dir).unwrap();
    let name = build.binary.file_name().unwrap();
    let executable = output_dir.join(name);
    // In a folder of its own, since a link next to the artifact finds it anyway.
    let links = build.root.join("links");
    fs::create_dir(&links).unwrap();
    let link = links.join(name);
    #[cfg(unix)]
    std::os::unix::fs::symlink(executable, &link).unwrap();
    #[cfg(windows)]
    std::os::windows::fs::symlink_file(executable, &link).unwrap();
    let found = run(&link);
    assert_eq!(
        fs::canonicalize(&found).expect(&found),
        fs::canonicalize(output_dir.join("from_executable.txt")).unwrap()
    );
}

/// The path of the artifact that the shared library at `path` gets.
fn load(path: &Path) -> String {
    type ArtifactPath = unsafe extern "C" fn(*mut u8, usize) -> usize;

    #[cfg(unix)]
    let function = {
        use std::{ffi::CString, os::unix::ffi::OsStrExt as _};

        let path = CString::new(path.as_os_str().as_bytes()).unwrap();
        // SAFETY: the library is `fspy_artifact_test_fixture`, which runs
        // no code when it's loaded.
        let library = unsafe { libc::dlopen(path.as_ptr(), libc::RTLD_NOW) };
        assert!(!library.is_null(), "{path:?}");
        // SAFETY: `library` stays loaded.
        unsafe { libc::dlsym(library, c"artifact_path".as_ptr()) }
    };
    #[cfg(windows)]
    let function = {
        use std::os::windows::ffi::OsStrExt as _;

        use winapi::um::libloaderapi::{GetProcAddress, LoadLibraryW};

        let path: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        // SAFETY: the library is `fspy_artifact_test_fixture`, which runs
        // no code of its own when it's loaded.
        let library = unsafe { LoadLibraryW(path.as_ptr()) };
        assert!(!library.is_null(), "{}", std::io::Error::last_os_error());
        // SAFETY: `library` stays loaded.
        unsafe { GetProcAddress(library, c"artifact_path".as_ptr()) }
    };
    assert!(!function.is_null());
    // SAFETY: the function has this signature.
    let function = unsafe { std::mem::transmute::<*mut _, ArtifactPath>(function) };
    let mut buffer = vec![0; 8192];
    // SAFETY: the buffer is valid for its length.
    let len = unsafe { function(buffer.as_mut_ptr(), buffer.len()) };
    buffer.truncate(len);
    String::from_utf8(buffer).unwrap()
}

/// The library isn't in the executable's folder, and its path is longer than
/// Windows's `MAX_PATH`.
#[test]
fn shared_library_finds_its_artifact_in_a_long_path() {
    let build = build("library.node", CDYLIB);
    let mut output_dir = build.root.clone();
    if cfg!(windows) {
        // `LoadLibraryW` needs this form for a long path.
        output_dir = fs::canonicalize(output_dir).unwrap();
    }
    for _ in 0..3 {
        output_dir.push("d".repeat(200));
    }
    let artifact = output_dir.join("from_cdylib.txt");
    assert_eq!(extract(&build.binary, &output_dir).unwrap(), [artifact.as_path()]);
    let found = load(&output_dir.join("library.node"));
    assert_eq!(fs::canonicalize(&found).expect(&found), fs::canonicalize(&artifact).unwrap());
    assert!(found.len() > 600);
}

/// Node.js loads addons by a `\\?\` path.
#[cfg(windows)]
#[test]
fn shared_library_loaded_by_a_verbatim_path_finds_its_artifact_by_a_plain_one() {
    let build = build("library.node", CDYLIB);
    let output_dir = fs::canonicalize(&build.root).unwrap().join("dist");
    let artifact = output_dir.join("from_cdylib.txt");
    extract(&build.binary, &output_dir).unwrap();
    let found = load(&output_dir.join("library.node"));
    assert!(output_dir.to_str().unwrap().starts_with(r"\\?\"));
    assert!(!found.starts_with(r"\\?\"), "{found}");
    assert_eq!(fs::canonicalize(&found).expect(&found), fs::canonicalize(&artifact).unwrap());
}
