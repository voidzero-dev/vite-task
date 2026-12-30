//! Output archive creation and extraction using tar + zstd compression.

use std::{
    fs::File,
    io::{self, Read},
    time::Instant,
};

use vt_path::{AbsolutePath, RelativePathBuf};
use vt_str::Str;

use super::output_versions::{OutputVersion, Recording};

/// Create a tar.zst archive from workspace-relative output paths and output
/// folder paths.
///
/// A regular file is stored with its contents. A symbolic link is stored as a
/// link with its target, never followed, so a link to a directory or a
/// dangling link round-trips as the task left it. A folder is stored without
/// its contents, so that extracting recreates it even when nothing is in it.
/// Paths that no longer exist are silently skipped (the task may delete
/// temporary files during execution).
///
/// The versions of the outputs are recorded next to the archive, so that a hit
/// can skip restoring them (see [`super::output_versions`]).
///
/// # Errors
///
/// Returns an error if creating the archive file or adding entries fails.
pub fn create_output_archive(
    workspace_root: &AbsolutePath,
    output_files: &[RelativePathBuf],
    output_folders: &[RelativePathBuf],
    archive_path: &AbsolutePath,
) -> anyhow::Result<()> {
    let file = File::create(archive_path.as_path())?;
    let encoder = zstd::Encoder::new(file, 0)?.auto_finish();
    let mut builder = tar::Builder::new(encoder);
    let mut recording = Recording::new(archive_path);
    // Every version is looked up after this, and before its output is read, so
    // a later change to an output always gives it another one.
    let now = recording.read_clock();
    let mut record = |path: &RelativePathBuf, version: Option<OutputVersion>| {
        let is_settled = |version: &OutputVersion| now.is_some_and(|now| version.is_settled(&now));
        recording.push(Some(path.clone()), version.filter(is_settled));
    };

    for rel_path in output_folders {
        let abs_path = workspace_root.join(rel_path);
        let version = OutputVersion::of_path(&abs_path);
        let metadata = match std::fs::symlink_metadata(abs_path.as_path()) {
            Ok(m) => m,
            Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
            Err(err) => return Err(err.into()),
        };
        if metadata.is_dir() {
            let mut header = tar::Header::new_gnu();
            header.set_metadata(&metadata);
            header.set_cksum();
            builder.append_data(&mut header, rel_path.as_str(), io::empty())?;
            record(rel_path, version);
        }
    }

    for rel_path in output_files {
        let abs_path = workspace_root.join(rel_path);
        let version = OutputVersion::of_path(&abs_path);
        // Skip files that no longer exist (task may delete temp files between
        // glob walk and archiving). Any other error is propagated.
        let metadata = match std::fs::symlink_metadata(abs_path.as_path()) {
            Ok(m) => m,
            Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
            Err(err) => return Err(err.into()),
        };
        if metadata.is_file() {
            let mut file = File::open(abs_path.as_path())?;
            let mut header = tar::Header::new_gnu();
            header.set_metadata(&metadata);
            header.set_cksum();
            builder.append_data(&mut header, rel_path.as_str(), &mut file)?;
            record(rel_path, version);
        } else if metadata.file_type().is_symlink() {
            let target = std::fs::read_link(abs_path.as_path())?;
            let mut header = tar::Header::new_gnu();
            header.set_metadata(&metadata);
            header.set_entry_type(tar::EntryType::Symlink);
            header.set_size(0);
            builder.append_link(&mut header, rel_path.as_str(), target)?;
            record(rel_path, version);
        }
    }

    builder.finish()?;
    recording.save();
    Ok(())
}

/// The size of the file at `path`, such as an archive, or `None` if it can't
/// be read. Only for logging.
pub fn file_size(path: &AbsolutePath) -> Option<u64> {
    std::fs::metadata(path.as_path()).ok().map(|metadata| metadata.len())
}

/// Extract a tar.zst archive, restoring files, folders and symbolic links
/// relative to workspace root, and record their versions as
/// [`create_output_archive`] does.
///
/// Parent directories are created automatically. Existing files are overwritten.
///
/// # Errors
///
/// Returns an error if opening the archive or extracting entries fails.
pub fn extract_output_archive(
    workspace_root: &AbsolutePath,
    archive_path: &AbsolutePath,
) -> anyhow::Result<()> {
    let start = Instant::now();
    let file = File::open(archive_path.as_path())?;
    let decoder = zstd::Decoder::new(file)?;
    let mut archive = tar::Archive::new(decoder);
    let mut recording = Recording::new(archive_path);
    unpack(&mut archive, workspace_root, &mut recording)?;
    // Waiting for a slow clock must not cost more than the record can save.
    recording.save_restored(workspace_root, start.elapsed() / 10);
    Ok(())
}

/// [`tar::Archive::unpack`], except that it adds what it unpacks to
/// `recording`, and that on Windows a restored link whose target is a directory
/// becomes a directory link: `tar` creates every link with `symlink_file`
/// there, and Windows doesn't follow a file link to a directory. Links are
/// fixed up once every entry is unpacked, so their targets exist when they are
/// checked.
fn unpack(
    archive: &mut tar::Archive<impl Read>,
    workspace_root: &AbsolutePath,
    recording: &mut Recording,
) -> anyhow::Result<()> {
    // As `tar::Archive::unpack` does: the canonical root is a verbatim (`\\?\`)
    // path on Windows, which lifts its path length limit.
    let root = std::fs::canonicalize(workspace_root.as_path())
        .unwrap_or_else(|_| workspace_root.as_path().to_path_buf());
    let mut record = |entry: &tar::Entry<'_, _>, is_unpacked: bool| -> io::Result<()> {
        let path = RelativePathBuf::new(entry.path()?).ok().filter(|_| is_unpacked);
        let version = path
            .as_ref()
            .and_then(|path| OutputVersion::of_unpacked(&workspace_root.join(path), entry));
        recording.push(path, version);
        Ok(())
    };
    let (mut folders, mut links) = (Vec::new(), Vec::new());
    for entry in archive.entries()? {
        let mut entry = entry?;
        if entry.header().entry_type().is_dir() {
            folders.push(entry);
            continue;
        }
        let is_unpacked = entry.unpack_in(&root)?;
        if cfg!(windows) && is_unpacked && entry.header().entry_type().is_symlink() {
            links.push(entry);
        } else {
            record(&entry, is_unpacked)?;
        }
    }
    // Last and deepest first, as `tar::Archive::unpack` does, so that a
    // read-only folder doesn't get in the way of what goes into it.
    folders.sort_by(|a, b| b.path_bytes().cmp(&a.path_bytes()));
    for mut folder in folders {
        let is_unpacked = folder.unpack_in(&root)?;
        record(&folder, is_unpacked)?;
    }
    for entry in links {
        #[cfg(windows)]
        {
            let link = root.join(entry.path()?);
            let target = std::fs::read_link(&link)?;
            if link.parent().is_some_and(|parent| parent.join(&target).is_dir()) {
                std::fs::remove_file(&link)?;
                std::os::windows::fs::symlink_dir(&target, &link)?;
            }
        }
        record(&entry, true)?;
    }
    Ok(())
}

/// Read a tar.zst output archive from `reader` to the end without writing any
/// files, which checks that it decodes, calling `on_file` with the path of
/// each file and symbolic link in it. Folders, which are stored so that
/// extracting recreates them, aren't passed.
///
/// # Errors
///
/// Returns an error if reading fails or the archive doesn't decode.
pub fn read_output_archive(reader: impl Read, mut on_file: impl FnMut(&str)) -> io::Result<()> {
    let mut archive = tar::Archive::new(zstd::Decoder::new(reader)?);
    for entry in archive.entries()? {
        let mut entry = entry?;
        if !entry.header().entry_type().is_dir() {
            on_file(&entry.path()?.to_string_lossy());
        }
        io::copy(&mut entry, &mut io::sink())?;
    }
    // Decode the rest of the stream too, so a truncated zstd frame after the
    // end of the tar data is caught.
    io::copy(&mut archive.into_inner(), &mut io::sink())?;
    Ok(())
}

/// The files and symbolic links in the output archive at `archive_path`,
/// sorted by path: see [`read_output_archive`].
///
/// # Errors
///
/// Returns an error if reading the archive fails or it doesn't decode.
pub fn list_output_files(archive_path: &AbsolutePath) -> io::Result<Vec<Str>> {
    let mut paths = Vec::new();
    read_output_archive(File::open(archive_path.as_path())?, |path| paths.push(Str::from(path)))?;
    paths.sort_unstable();
    Ok(paths)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use vt_path::AbsolutePathBuf;

    use super::*;

    #[test]
    fn listing_names_files_but_not_folders() {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = AbsolutePathBuf::new(tmp.path().to_path_buf()).unwrap();
        fs::create_dir_all(root.join("dist/empty").as_path()).unwrap();
        fs::write(root.join("dist/b.js").as_path(), "b").unwrap();
        fs::write(root.join("dist/a.js").as_path(), "a").unwrap();
        let rel = |path: &str| RelativePathBuf::new(path).unwrap();
        let archive = root.join("out.tar.zst");
        create_output_archive(
            &root,
            &[rel("dist/b.js"), rel("dist/a.js")],
            &[rel("dist"), rel("dist/empty")],
            &archive,
        )
        .unwrap();

        let files = list_output_files(&archive).unwrap();
        assert_eq!(files, [Str::from("dist/a.js"), Str::from("dist/b.js")]);
    }

    #[test]
    fn check_accepts_only_complete_archives() {
        let tmp = tempfile::TempDir::new().unwrap();
        let dir = AbsolutePathBuf::new(tmp.path().to_path_buf()).unwrap();
        let output = RelativePathBuf::new("output.txt").unwrap();
        std::fs::write(dir.join(&output).as_path(), "built\n".repeat(1000)).unwrap();
        let archive_path = dir.join("output.tar.zst");
        create_output_archive(&dir, &[output], &[], &archive_path).unwrap();
        let archive = std::fs::read(archive_path.as_path()).unwrap();
        read_output_archive(archive.as_slice(), |_| {}).unwrap();

        for corrupt in [&archive[..archive.len() - 1], b"corrupt"] {
            assert!(read_output_archive(corrupt, |_| {}).is_err());
        }
    }

    fn symlink(target: &str, link: &AbsolutePath, directory: bool) {
        #[cfg(unix)]
        {
            let _ = directory;
            std::os::unix::fs::symlink(target, link.as_path()).unwrap();
        }
        #[cfg(windows)]
        if directory {
            std::os::windows::fs::symlink_dir(target, link.as_path()).unwrap();
        } else {
            std::os::windows::fs::symlink_file(target, link.as_path()).unwrap();
        }
    }

    // Unix only: Windows doesn't resolve a relative link target with `/`
    // separators, such as `pkg/index.js`, which is how `tar` stores targets.
    #[cfg(unix)]
    #[test]
    fn symlinks_round_trip_as_links() {
        let tmp = tempfile::TempDir::new().unwrap();
        let dir = AbsolutePathBuf::new(tmp.path().to_path_buf()).unwrap();
        fs::create_dir_all(dir.join("dist/pkg")).unwrap();
        fs::write(dir.join("dist/pkg/index.js"), "export default 42;").unwrap();
        let links = [
            ("file.js", "pkg/index.js", false),
            ("dependency", "pkg", true),
            ("dangling", "missing", false),
        ];
        for (name, target, directory) in links {
            symlink(target, &dir.join("dist").join(name), directory);
        }
        let files = ["dist/pkg/index.js", "dist/file.js", "dist/dependency", "dist/dangling"]
            .map(|path| RelativePathBuf::new(path).unwrap());
        let archive_path = dir.join("output.tar.zst");
        create_output_archive(&dir, &files, &[], &archive_path).unwrap();

        fs::remove_dir_all(dir.join("dist")).unwrap();
        extract_output_archive(&dir, &archive_path).unwrap();
        for (name, target, _) in links {
            let restored = fs::read_link(dir.join("dist").join(name)).unwrap();
            assert_eq!(
                RelativePathBuf::new(restored).unwrap(),
                RelativePathBuf::new(target).unwrap()
            );
        }
        assert_eq!(fs::read_to_string(dir.join("dist/file.js")).unwrap(), "export default 42;");
        assert_eq!(
            fs::read_to_string(dir.join("dist/dependency/index.js")).unwrap(),
            "export default 42;"
        );
        assert!(!dir.join("dist/dangling").as_path().exists());
    }

    #[test]
    fn restore_rejects_writing_through_a_link_outside_the_workspace() {
        let tmp = tempfile::TempDir::new().unwrap();
        let dir = AbsolutePathBuf::new(tmp.path().to_path_buf()).unwrap();
        let outside = tempfile::TempDir::new().unwrap();
        let sentinel = outside.path().join("sentinel.txt");
        fs::write(&sentinel, "archived").unwrap();
        symlink(outside.path().to_str().unwrap(), &dir.join("link"), true);
        let files = ["link", "link/sentinel.txt"].map(|path| RelativePathBuf::new(path).unwrap());
        let archive_path = dir.join("output.tar.zst");
        create_output_archive(&dir, &files, &[], &archive_path).unwrap();
        fs::write(&sentinel, "must remain unchanged").unwrap();

        let restored = dir.join("restored");
        fs::create_dir_all(&restored).unwrap();
        assert!(extract_output_archive(&restored, &archive_path).is_err());
        assert_eq!(fs::read_to_string(&sentinel).unwrap(), "must remain unchanged");
    }

    #[test]
    fn extracting_recreates_empty_folders() {
        let tmp = tempfile::TempDir::new().unwrap();
        let source = AbsolutePathBuf::new(tmp.path().join("source")).unwrap();
        let rel = |path: &str| RelativePathBuf::new(path).unwrap();
        std::fs::create_dir_all(source.join("out/empty").as_path()).unwrap();
        std::fs::write(source.join("out/a.txt").as_path(), "a").unwrap();
        let archive_path = AbsolutePathBuf::new(tmp.path().join("output.tar.zst")).unwrap();
        create_output_archive(&source, &[rel("out/a.txt")], &[rel("out/empty")], &archive_path)
            .unwrap();

        let target = AbsolutePathBuf::new(tmp.path().join("target")).unwrap();
        std::fs::create_dir_all(target.as_path()).unwrap();
        extract_output_archive(&target, &archive_path).unwrap();
        assert!(target.join("out/empty").as_path().is_dir());
        assert_eq!(std::fs::read_to_string(target.join("out/a.txt").as_path()).unwrap(), "a");
    }
}
