use std::{fs, io, path::Path};

const USAGE: &str = "Usage: vtt fs <op> <arg>... [<op> <arg>...]...";

/// fs `<op>` `<arg>`... \[`<op>` `<arg>`...\]...
///
/// Makes a sequence of file system calls in one process, in order. vt caches
/// each part of an `&&` command on its own, so an access pattern that spans
/// several calls, such as reading a file and writing it back, has to stay in
/// one process. Each operation is its name followed by a fixed number of
/// arguments:
///
/// - `read <file>`: read the file. A missing file isn't an error, like a tool
///   probing for its cache.
/// - `write <file> <content>`: create or truncate the file and write
///   `<content>`. The parent folder must exist.
/// - `stat <path>`: read the path's metadata, following symlinks. A missing
///   path isn't an error.
/// - `list <dir>`: read every entry of the folder. A missing folder isn't an
///   error.
/// - `walk <dir>`: read every entry of the folder and of every folder under
///   it, without following symlinks, like a tool crawling a project. A
///   missing folder isn't an error.
/// - `rm <path>`: remove the file, or the folder and everything in it, like
///   `rm -r`. A missing path isn't an error, like a tool cleaning its output
///   folder.
/// - `mkdir <dir>`: create the folder and any missing parents, like
///   `mkdir -p`.
/// - `rename <from> <to>`: move the file or folder `<from>` to `<to>`, like
///   a tool writing under a temporary name and renaming it into place.
/// - `copy-folder <from> <to>`: copy the folder `<from>` to `<to>`, which must
///   not exist. On macOS, this is one `clonefile` call, as in Bun's
///   `fs.cpSync`, which opens nothing in the folder.
/// - `barrier <dir> <prefix> <count>`: join a barrier, as `vtt barrier` does.
/// - `wait-tick <path> <file>`: wait until the clock that the file system takes
///   times from has moved on since the path last changed, so that its next
///   change gets a later time. Makes `<file>` to read the clock, which must be
///   in another folder.
///
/// Prints nothing. The first call that fails stops the sequence with an error
/// naming the operation.
///
/// Example: `vtt fs read state.txt write state.txt v1`
pub fn run(args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    if args.is_empty() {
        return Err(USAGE.into());
    }
    let mut ops = args.as_slice();
    while !ops.is_empty() {
        let (result, rest) = match ops {
            ["read", file, rest @ ..] => (allow_missing(fs::read(file)), rest),
            ["write", file, content, rest @ ..] => (fs::write(file, content), rest),
            ["stat", path, rest @ ..] => (allow_missing(fs::metadata(path)), rest),
            ["list", dir, rest @ ..] => (allow_missing(list(dir)), rest),
            ["walk", dir, rest @ ..] => (allow_missing(walk(Path::new(dir))), rest),
            ["rm", path, rest @ ..] => (allow_missing(remove(path)), rest),
            ["mkdir", dir, rest @ ..] => (fs::create_dir_all(dir), rest),
            ["rename", from, to, rest @ ..] => (fs::rename(from, to), rest),
            ["copy-folder", from, to, rest @ ..] => (copy_folder(from, to), rest),
            ["barrier", dir, prefix, count, rest @ ..] => {
                crate::barrier::wait(Path::new(dir), prefix, count.parse()?)?;
                (Ok(()), rest)
            }
            ["wait-tick", path, file, rest @ ..] => (wait_tick(path, file), rest),
            _ => return Err(format!("{USAGE}\nunexpected arguments: {}", ops.join(" ")).into()),
        };
        let op = &ops[..ops.len() - rest.len()];
        result.map_err(|err| format!("vtt fs {}: {err}", op.join(" ")))?;
        ops = rest;
    }
    Ok(())
}

fn list(dir: &str) -> io::Result<()> {
    fs::read_dir(dir)?.try_for_each(|entry| entry.map(drop))
}

fn walk(dir: &Path) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            walk(&entry.path())?;
        }
    }
    Ok(())
}

fn wait_tick(path: &str, file: &str) -> io::Result<()> {
    let mut time = fs::metadata(path)?.modified()?;
    // The clock may have moved on already when the path changed, so wait for it
    // to do so twice. A new file has the clock's time, while one that changes
    // after its times were read can have a more exact one.
    for _ in 0..2 {
        loop {
            allow_missing(fs::remove_file(file))?;
            fs::write(file, "")?;
            let now = fs::metadata(file)?.modified()?;
            if now > time {
                time = now;
                break;
            }
        }
    }
    Ok(())
}

fn remove(path: &str) -> io::Result<()> {
    if fs::symlink_metadata(path)?.is_dir() {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    }
}

#[cfg(target_os = "macos")]
fn copy_folder(from: &str, to: &str) -> io::Result<()> {
    let from = std::ffi::CString::new(from)?;
    let to = std::ffi::CString::new(to)?;
    // SAFETY: both paths end with a NUL.
    if unsafe { libc::clonefile(from.as_ptr(), to.as_ptr(), 0) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(not(target_os = "macos"))]
fn copy_folder(from: &str, to: &str) -> io::Result<()> {
    crate::cp::copy_dir_recursive(Path::new(from), Path::new(to))
        .map_err(|err| io::Error::other(err.to_string()))
}

fn allow_missing<T>(result: io::Result<T>) -> io::Result<()> {
    match result {
        Ok(_) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
    }
}
