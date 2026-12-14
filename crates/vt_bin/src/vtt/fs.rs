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
/// - `clean <dir>`: look at each entry of the folder, then remove it, and
///   keep the folder, like a bundler that empties its output folder before
///   it writes. A missing folder isn't an error.
/// - `rm-listed <file>`: remove each path that a line of the file names, as
///   `rm` does, like a tool whose config says which folders it empties
///   before it writes. An empty file removes nothing.
/// - `mkdir <dir>`: create the folder and any missing parents, like
///   `mkdir -p`.
/// - `rename <from> <to>`: move the file or folder `<from>` to `<to>`, like
///   a tool writing under a temporary name and renaming it into place.
/// - `copy <from> <to>`: copy the file, or the folder and everything in it,
///   like `cp -r`, creating the folder `<to>` if it's missing. Files already
///   in `<to>` stay, like a tool that writes its outputs without cleaning.
/// - `copy-listed <file> <dir>`: copy each path that a line of the file names
///   into the folder `<dir>` under its own name, as `copy` does, like a tool
///   whose config says what it emits. An empty file copies nothing and
///   creates no folder.
///
/// `{NAME}` in an argument stands for the value of the env `NAME`, like a
/// tool whose output folder follows an env. An env that isn't set is an
/// error.
///
/// Prints nothing. The first call that fails stops the sequence with an error
/// naming the operation.
///
/// Example: `vtt fs read state.txt write state.txt v1`
pub fn run(args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    let args = args.iter().map(|arg| expand_envs(arg)).collect::<Result<Vec<String>, _>>()?;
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
            ["clean", dir, rest @ ..] => (allow_missing(clean(Path::new(dir))), rest),
            ["rm-listed", file, rest @ ..] => (remove_listed(file), rest),
            ["mkdir", dir, rest @ ..] => (fs::create_dir_all(dir), rest),
            ["rename", from, to, rest @ ..] => (fs::rename(from, to), rest),
            ["copy", from, to, rest @ ..] => (copy(Path::new(from), Path::new(to)), rest),
            ["copy-listed", file, dir, rest @ ..] => (copy_listed(file, Path::new(dir)), rest),
            _ => return Err(format!("{USAGE}\nunexpected arguments: {}", ops.join(" ")).into()),
        };
        let op = &ops[..ops.len() - rest.len()];
        result.map_err(|err| format!("vtt fs {}: {err}", op.join(" ")))?;
        ops = rest;
    }
    Ok(())
}

/// Replace each `{NAME}` in `arg` with the value of the env `NAME`.
fn expand_envs(arg: &str) -> Result<String, Box<dyn std::error::Error>> {
    let mut expanded = String::new();
    let mut rest = arg;
    while let Some((before, after)) = rest.split_once('{') {
        let (name, after) =
            after.split_once('}').ok_or_else(|| format!("vtt fs: unclosed `{{` in {arg}"))?;
        let value = std::env::var(name).map_err(|_| format!("vtt fs: env {name} isn't set"))?;
        expanded.push_str(before);
        expanded.push_str(&value);
        rest = after;
    }
    expanded.push_str(rest);
    Ok(expanded)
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

fn copy(from: &Path, to: &Path) -> io::Result<()> {
    if !from.is_dir() {
        // Read and write, so every platform opens `to` for writing.
        // `fs::copy` clones the file on macOS, which opens neither.
        return fs::write(to, fs::read(from)?);
    }
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        copy(&entry.path(), &to.join(entry.file_name()))?;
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

fn clean(dir: &Path) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if fs::symlink_metadata(&path)?.is_dir() {
            fs::remove_dir_all(&path)?;
        } else {
            fs::remove_file(&path)?;
        }
    }
    Ok(())
}

fn remove_listed(file: &str) -> io::Result<()> {
    fs::read_to_string(file)?
        .lines()
        .map(str::trim)
        .filter(|path| !path.is_empty())
        .try_for_each(|path| allow_missing(remove(path)))
}

fn copy_listed(file: &str, dir: &Path) -> io::Result<()> {
    fs::read_to_string(file)?.lines().map(str::trim).filter(|path| !path.is_empty()).try_for_each(
        |path| {
            let from = Path::new(path);
            let name = from.file_name().ok_or(io::ErrorKind::InvalidInput)?;
            fs::create_dir_all(dir)?;
            copy(from, &dir.join(name))
        },
    )
}

fn allow_missing<T>(result: io::Result<T>) -> io::Result<()> {
    match result {
        Ok(_) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
    }
}
